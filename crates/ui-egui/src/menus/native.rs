//! The macOS system menu uses the ordered catalogue of the window's menu, not a second command list.
//! The shared native driver forwards the system's key equivalents and owns the AppKit lifecycle.

use std::path::Path;

use craft::keymap::CommandRef;
use craft::menu::{Item, ItemRole, Menu, MenuBar, MenuRole, Node};
use loopcraft_engine::{COMMANDS, Command, LINKS};
use loopcraft_project::PluginKind;
use serde_json::{Value, json};

use super::{CatalogRow, MENUS, catalogue};

const RECENT: &str = "loopcraft.menu.recent";
const CLEAR_RECENT: &str = "loopcraft.menu.clearRecent";
const TEMPLATE: &str = "loopcraft.menu.template";
const GENERATOR: &str = "loopcraft.menu.generator";
const INSTALLED: &str = "loopcraft.menu.installed";
const SCRIPTS_FOLDER: &str = "loopcraft.menu.scriptsFolder";
const CHECK_UPDATES: &str = "loopcraft.menu.checkUpdates";
const LINK: &str = "loopcraft.menu.link";

/// Dynamic items are a snapshot, refreshed apart from every frame's state. A click retains each
/// item's identity instead of the index it had in the menu (the list could have changed meanwhile).
#[derive(Default)]
struct Dynamic {
    recent: Vec<(String, bool)>,
    templates: Vec<String>,
    scripts: Vec<String>,
    instruments: Vec<(String, Value)>,
    generators: Vec<PluginKind>,
}

fn auxiliary(id: &str, label: impl Into<String>, params: Value) -> Node {
    Item::new(CommandRef::with_params(id, params), label).into()
}

fn command(c: &Command, label: &str) -> Option<Node> {
    // The shared layout supplies the built-in Quit, which enters the existing close-confirmation
    // path even when a minimized window cannot paint. The app's Exit command remains bindable.
    if c.id == "file.exit" {
        return None;
    }
    let item = Item::new(CommandRef::new(c.id), label);
    Some(
        match c.id {
            "help.about" => item.role(ItemRole::About),
            "options.general" => item.role(ItemRole::Settings),
            _ => item,
        }
        .into(),
    )
}

fn recent(dynamic: &Dynamic) -> Node {
    let mut rows = Vec::new();
    for (path, there) in &dynamic.recent {
        let file = Path::new(path);
        let basename = file.file_name().map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned());
        let detail = if *there { file.parent().map_or_else(String::new, |parent| parent.to_string_lossy().into_owned()) } else { "no longer there".to_owned() };
        let label = if detail.is_empty() { basename } else { format!("{basename} — {detail}") };
        rows.push(auxiliary(RECENT, label, json!({"path": path})));
    }
    if rows.is_empty() {
        rows.push(Node::heading("No recent projects"));
    } else {
        rows.extend([Node::Separator, Item::new(CLEAR_RECENT, "Clear list").into()]);
    }
    Node::submenu("Recent", rows)
}

fn extras(top: &str, sub: &str, rows: &mut Vec<Node>, dynamic: &Dynamic) {
    match (top, sub) {
        ("File", "New from template") if !dynamic.templates.is_empty() => {
            rows.push(Node::Separator);
            rows.extend(dynamic.templates.iter().map(|name| auxiliary(TEMPLATE, name.clone(), json!({"name": name}))));
        }
        ("Tools", "Scripts") => {
            if !dynamic.scripts.is_empty() {
                rows.push(Node::Separator);
                rows.extend(dynamic.scripts.iter().map(|name| Item::new(crate::scripts::command(name), name.clone()).into()));
            }
            rows.extend([Node::Separator, Item::new(SCRIPTS_FOLDER, "Open scripts folder").into()]);
        }
        _ => {}
    }
}

fn model(dynamic: &Dynamic) -> MenuBar {
    let mut menus = Vec::new();
    for (top, _) in MENUS {
        let mut rows = Vec::new();
        for row in catalogue(top) {
            match row {
                CatalogRow::Command(c, label) => {
                    rows.extend(command(c, label));
                    if c.id == "file.open" {
                        rows.push(recent(dynamic));
                    }
                }
                CatalogRow::Submenu(sub, children) => {
                    let mut nodes: Vec<_> = children.into_iter().filter_map(|(c, label)| command(c, label)).collect();
                    extras(top, sub, &mut nodes, dynamic);
                    rows.push(Node::submenu(sub, nodes));
                }
            }
        }
        match top {
            "Add" => {
                if let Some(c) = COMMANDS.iter().find(|c| c.id == "view.pluginPicker") {
                    rows.extend(command(c, c.label));
                }
                rows.extend(
                    dynamic.generators.iter().map(|&kind| auxiliary(GENERATOR, super::workspace::kind_label(kind).into_owned(), json!({"kind": kind.id()}))),
                );
                if !dynamic.instruments.is_empty() {
                    rows.extend([Node::Separator, Node::heading("Installed")]);
                    rows.extend(dynamic.instruments.iter().map(|(name, params)| auxiliary(INSTALLED, name.clone(), params.clone())));
                }
            }
            "Help" => {
                rows.push(Item::new(CHECK_UPDATES, "Check for Updates…").into());
                rows.extend(LINKS.iter().map(|(id, label, _)| auxiliary(LINK, *label, json!({"id": id}))));
            }
            _ => {}
        }
        let role = match top {
            "File" => MenuRole::File,
            "Edit" => MenuRole::Edit,
            "View" => MenuRole::View,
            "Help" => MenuRole::Help,
            _ => MenuRole::Other,
        };
        menus.push(Menu::new(top, rows).role(role));
    }
    MenuBar::new(menus)
}

/// Resolve native system shortcut clashes against the whole keymap, not just menu rows.
#[cfg(any(target_os = "macos", test))]
fn native_layout(bar: &MenuBar, name: &str, keymap: &craft::keymap::Keymap) -> craft::menu::Layout {
    use craft::keymap::{Chord, Key, Mods};
    use craft::menu::{LayoutOptions, mac_layout};
    let holder = |chord: &Chord| {
        keymap.holder(chord).filter(|command| {
            // The built-in guarded Quit represents file.exit at the system's usual shortcut.
            command.id != "file.exit" || *chord != Chord::new(Mods::CMD, Key::Q)
        })
    };
    mac_layout(bar, &LayoutOptions::new(name).keys(&holder))
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use crate::LoopcraftApp;
    use crate::menus::{Chosen, apply};
    use craft::menu::{Gate, ItemState, NativeMenu, apply_keymap, apply_state, mac};
    use craft::ui::contract::Tracked;
    use craft::ui::runtime::commands::{self, FireSource};
    use craft::ui::runtime::open::{OpenRequest, request_open};
    use craft::ui::runtime::overlay::{OpenFilter, any_open};
    use craft::ui::runtime::windows::WindowHost;
    use egui::{Context, Ui};
    use loopcraft_engine::{Session, prefs};
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    impl Dynamic {
        fn read(session: &Session) -> Self {
            Self {
                recent: prefs::recent_projects()
                    .into_iter()
                    .map(|path| {
                        let there = !session.is_gone(&path);
                        (path, there)
                    })
                    .collect(),
                templates: loopcraft_engine::bounce::templates(session.viewer()),
                scripts: loopcraft_engine::scripts::names(session.viewer()),
                instruments: loopcraft_engine::hosting::offered()
                    .into_iter()
                    .filter(|(_, f)| f.instrument)
                    .map(|(_, f)| (f.name, json!({"format": f.format, "path": f.path, "id": f.id})))
                    .collect(),
                generators: loopcraft_engine::workspace::visible_kinds().into_iter().filter(|k| k.is_generator()).collect(),
            }
        }
    }

    pub(crate) struct Native {
        bar: NativeMenu,
        name: &'static str,
        raw: MenuBar,
        model: Tracked<MenuBar>,
        next_refresh: Instant,
        revision: u64,
        pending: VecDeque<CommandRef>,
        last_dispatch_frame: Option<u64>,
    }

    fn gate(app: &LoopcraftApp, ctx: &Context) -> Gate {
        Gate::default()
            .modal(app.dialogs.shows_modal() || any_open(ctx, OpenFilter::Modal) || app.updates.is_installing())
            .recording_shortcut(app.session.view.settings == Some(prefs::Tab::Keyboard) && app.settings.recording_shortcut())
            .text_editing(WindowHost::of(ctx).typing())
    }

    impl Native {
        pub(crate) fn install(ctx: &Context, app: &LoopcraftApp, name: &'static str) -> Option<Self> {
            let raw = model(&Dynamic::read(&app.session));
            let mut model = Tracked::new(raw.clone());
            apply_keymap(&mut model, &app.keymap);
            let bar = mac::install_with(ctx, &native_layout(&model, name, &app.keymap).bar, mac::MacOptions::default().update_while_open(true))?;
            Some(Self { bar, name, raw, model, next_refresh: Instant::now(), revision: prefs::revision(), pending: VecDeque::new(), last_dispatch_frame: None })
        }

        /// Built-in Quit gets the close guard even when a minimized window runs no UI pass.
        pub(crate) fn poll(&mut self, app: &LoopcraftApp, ctx: &Context) {
            self.bar.set_gate(gate(app, ctx));
            self.bar.poll(ctx);
            self.pending.extend(self.bar.take_clicks(ctx));
            if !self.pending.is_empty() {
                ctx.request_repaint();
            }
        }

        pub(crate) fn frame(&mut self, app: &mut LoopcraftApp, ui: &Ui) {
            let ctx = ui.ctx();
            let now = Instant::now();
            let revision = prefs::revision();
            let opened = self.bar.take_opened();
            if opened || now >= self.next_refresh || revision != self.revision {
                self.next_refresh = now + Duration::from_secs(2);
                self.revision = revision;
                let raw = model(&Dynamic::read(&app.session));
                if raw != self.raw {
                    self.raw = raw;
                    self.model.edit(|bar| *bar = self.raw.clone());
                    app.scripts.stale();
                    ctx.request_repaint();
                }
            }
            // A discarded/repeated UI pass is still the same frame. In particular a
            // command fired through the runtime may not run until the next before_input.
            let frame = ctx.cumulative_frame_nr();
            if self.last_dispatch_frame != Some(frame)
                && let Some(command) = self.pending.pop_front()
            {
                self.last_dispatch_frame = Some(frame);
                if gate(app, ctx).allows_command(&command) {
                    run(app, ui, command);
                }
            }
            if !self.pending.is_empty() {
                ctx.request_repaint();
            }
            self.bar.set_gate(gate(app, ctx));
            let current_keymap = commands::keymap(ctx);
            let keymap = current_keymap.as_deref().unwrap_or(&app.keymap);
            apply_keymap(&mut self.model, keymap);
            apply_state(&mut self.model, |command| {
                if command.id.starts_with("loopcraft.menu.") {
                    return ItemState::default();
                }
                let r = commands::resolve(ctx, command.clone());
                ItemState::default()
                    .enabled(r.enabled)
                    .checked(r.checked)
                    .title(r.catalog_label.as_deref().is_some_and(|label| label != r.label.as_ref()).then(|| r.label.to_string()))
            });
            let model = &self.model;
            let name = self.name;
            // Keymap updates for non-menu commands must also invalidate native layout.
            let key = (model, keymap.shown_builds(), app.generation, revision);
            let _ = self.bar.sync_with(&key, || native_layout(model, name, keymap));
        }
    }

    fn run(app: &mut LoopcraftApp, ui: &Ui, command: CommandRef) {
        match command.id.as_str() {
            RECENT => {
                let Some(path) = command.params["path"].as_str() else { return };
                let Some(index) = prefs::recent_projects().iter().position(|p| p == path) else { return };
                apply(app, ui, Chosen::Recent(index, !app.session.is_gone(path)));
            }
            CLEAR_RECENT => apply(app, ui, Chosen::ClearRecent),
            TEMPLATE => {
                if let Some(name) = command.params["name"].as_str() {
                    apply(app, ui, Chosen::Template(name.to_owned()));
                }
            }
            GENERATOR => {
                if let Some(kind) = command.params["kind"].as_str().and_then(PluginKind::from_id).filter(|k| k.is_generator()) {
                    apply(app, ui, Chosen::Add(kind));
                }
            }
            INSTALLED => apply(app, ui, Chosen::AddInstalled(command.params)),
            SCRIPTS_FOLDER => apply(app, ui, Chosen::ScriptsFolder),
            CHECK_UPDATES => apply(app, ui, Chosen::CheckUpdates),
            LINK => {
                if let Some(id) = command.params["id"].as_str()
                    && let Some((_, _, url)) = LINKS.iter().find(|(link, _, _)| *link == id)
                {
                    request_open(ui.ctx(), OpenRequest::url(*url, true));
                }
            }
            _ => {
                commands::fire(ui.ctx(), command, FireSource::Menu);
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use system::Native;

#[cfg(test)]
mod tests {
    use super::*;
    use craft::menu::{Builtin, LayoutOptions, mac_layout};

    #[test]
    fn native_layout_keeps_the_catalogue_and_has_standard_app_commands() {
        let model = model(&Dynamic::default());
        let layout = mac_layout(&model, &LayoutOptions::new("LoopCraft Nightly"));
        let items = layout.bar.items();
        assert_eq!(layout.bar.menus.first().map(|menu| menu.title.as_str()), Some("LoopCraft Nightly"));
        assert!(items.iter().any(|it| matches!(Builtin::of(&it.command), Some(Builtin::Quit))));
        assert!(items.iter().any(|it| it.command.id == "help.about" && it.label == "About LoopCraft Nightly"));
        assert!(items.iter().any(|it| it.command.id == "options.general" && it.role == Some(ItemRole::Settings)));
        for c in
            COMMANDS.iter().filter(|c| MENUS.iter().any(|(top, _)| c.menu.strip_prefix(*top).is_some_and(|rest| rest.starts_with('/'))) && c.id != "file.exit")
        {
            assert!(items.iter().any(|it| it.command.id == c.id), "native menu lost {}", c.id);
        }
    }

    #[test]
    fn a_non_menu_binding_releases_the_system_close_shortcut() {
        use craft::keymap::{Binding, Chord, Key, Keymap, Mods, Platform, Policy, Scopes};
        let mut keymap = Keymap::new(crate::catalog_defs(&[], Platform::Mac), Scopes::new(), Platform::Mac);
        let chord = Chord::new(Mods::CMD, Key::W);
        let command = CommandRef::new("transport.play");
        keymap.assign(&command, Binding::new(chord), Policy::Steal).expect("bind Play");
        let layout = native_layout(&model(&Dynamic::default()), "LoopCraft", &keymap);
        assert!(layout.clashes.iter().any(|clash| clash.shortcut == chord && clash.command == command));
    }

    #[test]
    fn dynamic_items_keep_identity_not_list_position() {
        let dynamic = Dynamic {
            recent: vec![("/a/song.loopproj".into(), true), ("/b/song.loopproj".into(), false)],
            templates: vec!["Basic".into()],
            instruments: vec![("Instrument".into(), json!({"format":"VST3", "path":"/plugin", "id":"instrument"}))],
            ..Default::default()
        };
        let bar = model(&dynamic);
        let rows: Vec<_> = bar.items().into_iter().filter(|it| it.command.id == RECENT).collect();
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].command.key(), rows[1].command.key());
        assert_eq!(rows[0].command.params["path"], "/a/song.loopproj");
        assert_eq!(rows[1].command.params["path"], "/b/song.loopproj");
        assert!(bar.items().iter().any(|it| it.command.id == TEMPLATE && it.command.params["name"] == "Basic"));
        assert!(bar.items().iter().any(|it| it.command.id == INSTALLED && it.command.params["id"] == "instrument"));
    }
}
