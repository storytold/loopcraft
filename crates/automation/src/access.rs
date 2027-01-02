//! Check explicit file requests before either the local session or the UI bridge sees them.
use crate::Backend;
use craft_mcp::roots::{Access, Roots};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Scoped {
    backend: Box<dyn Backend>,
    roots: Roots,
    /// The roots as they were given, made absolute: a path may name one through a link.
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
}

impl Scoped {
    /// `backend` held to `roots`, which were made from the folders `read` and `write`.
    pub fn new(backend: Box<dyn Backend>, roots: Roots, read: &[PathBuf], write: &[PathBuf]) -> std::io::Result<Self> {
        let absolute = |folders: &[PathBuf]| folders.iter().map(std::path::absolute).collect::<std::io::Result<_>>();
        Ok(Scoped { backend, roots, read: absolute(read)?, write: absolute(write)? })
    }
}

/// Parameter names that name a file or folder. A request may hold one only at the top level, where a command takes it and
/// [`check`] resolves it (see [`PATHS`]); anywhere else, it is refused, so a command cannot read or write a path this check
/// never saw.
const FILE_KEYS: &[&str] =
    &["path", "sample", "soundfont", "folder", "out", "file", "dir", "output", "backup_folder", "plugin_folders", "add", "recent_projects"];

/// The first of [`FILE_KEYS`] in `value` that is not a top-level path [`check`] resolves, at any depth.
fn unchecked_file_key(value: &Value, top_level: bool) -> Option<&'static str> {
    match value {
        Value::Object(map) => map.iter().find_map(|(key, inner)| match FILE_KEYS.iter().copied().find(|file| *file == key.as_str()) {
            Some(file) if !(top_level && PATHS.iter().any(|(checked, _)| *checked == file)) => Some(file),
            _ => unchecked_file_key(inner, false),
        }),
        Value::Array(items) => items.iter().find_map(|item| unchecked_file_key(item, false)),
        _ => None,
    }
}

/// The parameters that [`check`] takes for the paths of files or folders.
const PATHS: [(&str, Access); 5] =
    [("path", Access::Read), ("soundfont", Access::Read), ("sample", Access::Read), ("folder", Access::Read), ("out", Access::Write)];

/// `params` with their relative paths made absolute. An empty path is not a path: it is left as it is.
fn absolute(params: &Value) -> Value {
    let mut params = if params.is_null() { json!({}) } else { params.clone() };
    for (key, _) in PATHS {
        let path = params[key].as_str().filter(|path| !path.is_empty()).and_then(|path| std::path::absolute(path).ok());
        if let Some(path) = path.as_deref().and_then(Path::to_str) {
            params[key] = json!(path);
        }
    }
    params
}

/// `folders` as a request to the running app gives them.
fn listed(folders: &[PathBuf]) -> Result<Value, String> {
    let folders: Option<Vec<&str>> = folders.iter().map(|folder| folder.to_str()).collect();
    Ok(json!(folders.ok_or("A root that is not valid Unicode cannot be sent to the running app.")?))
}

impl Backend for Scoped {
    /// Checks `method` (or the command of `engine.execute`) against the roots, then passes it on with the roots when the app or the session must check each file itself.
    fn call(&mut self, method: &str, request: &Value) -> Result<Value, String> {
        let (id, params) = match method {
            "engine.execute" => (request["command"].as_str().unwrap_or_default(), &request["params"]),
            _ => (method, request),
        };
        if id == "script.run" {
            return Err("Use the headless server for scripts. The running app cannot check each nested command against the bridge's file grants.".into());
        }
        // A library search is confined only through `engine.execute`, which hands the app or the headless session its roots.
        if method != "engine.execute" && id == "browser.search" {
            return Err("browser.search is run with engine.execute: a direct call would search outside the agent's read roots".into());
        }
        check(&self.roots, id, params)?;
        // The app runs in a folder of its own: it is given each path as it was checked here.
        let params = &absolute(params);
        // Commands find and name files that are not in the request (a preset, a new WAV beside the
        // project), and what a click or a key does is known only to the running app. So the roots go
        // with the request, and the app checks each file where it opens it (a screenshot's too, which
        // can be of a name that is kept for a recovery copy).
        if method == "engine.execute" {
            let held = json!({"command": id, "params": params, "read_roots": listed(&self.read)?, "write_roots": listed(&self.write)?});
            return self.backend.call("engine.actWithin", &held);
        }
        if method.starts_with("ui.") && method != "ui.widgets" {
            let held = json!({"method": method, "params": params, "read_roots": listed(&self.read)?, "write_roots": listed(&self.write)?});
            return self.backend.call("ui.actWithin", &held);
        }
        self.backend.call(method, params)
    }
}

/// Whether an empty `key` of command `id` clears what it names rather than naming a path.
fn clears(id: &str, key: &str) -> bool {
    id == "mixer.effect" && key == "sample"
}

/// The top-level file parameters (of [`PATHS`]) that command `id` takes. A command not listed takes none: one that carries
/// any of them is refused. The list is the inventory the checks hold each command to; `plugin.addInstalled` takes none, since
/// its `plugin` selector names an installed entry (see [`check`]).
fn takes(id: &str) -> &'static [&'static str] {
    match id {
        "file.importMidi" | "view.midiImport" => &["path", "soundfont"],
        "channel.add" | "mixer.effect" => &["sample"],
        "audio.batch" => &["folder", "out"],
        id if id.starts_with("file.export") => &["path", "out"],
        "file.open"
        | "file.openZip"
        | "file.save"
        | "file.saveAs"
        | "file.importSample"
        | "file.midiInfo"
        | "record.import"
        | "browser.addFolder"
        | "browser.removeFolder"
        | "browser.list"
        | "browser.preview"
        | "channel.sample"
        | "channel.loadState"
        | "mixer.loadState"
        | "pads.load"
        | "pads.fromFolder"
        | "script.check"
        | "ui.screenshot"
        | "channel.saveState"
        | "mixer.saveState" => &["path"],
        _ => &[],
    }
}

/// Whether an agent held to `roots` may run command `id` with `params`.
pub fn check(roots: &Roots, id: &str, params: &Value) -> Result<(), String> {
    let listed_keys = takes(id);
    for (key, _) in PATHS {
        if !listed_keys.contains(&key) && !params[key].is_null() {
            return Err(format!("{id} takes no '{key}' file here"));
        }
    }
    let write =
        id.starts_with("file.export") || matches!(id, "file.save" | "file.saveAs" | "ui.screenshot" | "preset.save" | "channel.saveState" | "mixer.saveState");
    if matches!(id, "file.save" | "file.saveAs") && !params["path"].is_string() {
        return Err("An agent must specify a destination inside its write root.".into());
    }
    if matches!(
        id,
        "file.saveNewVersion"
            | "file.revert"
            | "file.saveAsTemplate"
            | "file.recover"
            | "file.discardRecovery"
            | "file.backups"
            | "preset.save"
            | "script.save"
            | "script.list"
    ) || (id.starts_with("script.") && params["name"].is_string())
    {
        return Err(format!("{id} uses implicit paths outside the agent's file grants"));
    }
    if id == "audio.batch" && !(params["folder"].is_string() && params["out"].is_string()) {
        return Err("Specify both the input folder and the output folder for a batch.".into());
    }
    for (key, access) in PATHS {
        let access = if key == "path" && write { Access::Write } else { access };
        // An empty impulse response is cleared, not loaded: `mixer.effect` takes `sample: ""` for that.
        if let Some(path) = params[key].as_str().filter(|path| !(path.is_empty() && clears(id, key))) {
            roots.check(Path::new(path), access).map_err(|e| e.to_string())?;
        }
    }
    // A stored plugin is selected by its format, path and id, and that path names an installed entry, not a file (`plugin.addInstalled`
    // matches it against the installed list). Any other nested key is refused, whatever the command.
    let mut scanned = params.clone();
    if id == "plugin.addInstalled"
        && let Some(named) = scanned.get_mut("plugin").and_then(Value::as_object_mut)
    {
        named.remove("path");
    }
    if let Some(file) = unchecked_file_key(&scanned, true) {
        return Err(format!("{id} may not take '{file}' here: a file key is checked only at the top level, where the command takes it"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Headless;
    use loopcraft_engine::Session;

    /// A file key is checked only where a command takes it at the top level. One that a request holds anywhere else is
    /// refused, while an empty sample, a search and the commands that match stored names pass.
    #[test]
    fn a_file_key_elsewhere_in_a_request_is_refused_and_valid_keys_pass() {
        let dir = std::env::temp_dir().join(format!("loopcraft-automation-{}-file-keys", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let roots = Roots::required(std::slice::from_ref(&dir), std::slice::from_ref(&dir)).unwrap();
        assert!(check(&roots, "file.open", &json!({"path": &dir})).is_ok(), "a top-level path in the roots");
        assert!(check(&roots, "file.open", &json!({"path": &dir, "backup_folder": "/etc"})).is_err(), "an unchecked top-level key");
        assert!(check(&roots, "transport.tempo", &json!({"bpm": 99, "nested": {"sample": "/etc/x.wav"}})).is_err(), "a key nested in a request");
        assert!(check(&roots, "transport.tempo", &json!({"bpm": 99, "items": [{"folder": "/etc"}]})).is_err(), "a key inside a list");
        assert!(check(&roots, "mixer.effect", &json!({"insert": 1, "slot": 0, "sample": ""})).is_ok(), "an empty sample clears an impulse response");
        assert!(check(&roots, "browser.search", &json!({"query": "kick", "limit": 5})).is_ok(), "a search takes no path");
        assert!(check(&roots, "plugin.addInstalled", &json!({"plugin": 2, "path": "stored name"})).is_err(), "a top-level path is not the selector");
        assert!(
            check(&roots, "plugin.addInstalled", &json!({"plugin": {"format": "vst3", "path": "stored name", "id": "x"}})).is_ok(),
            "a stored plugin's path is matched, not opened"
        );
        assert!(check(&roots, "browser.removeFolder", &json!({"path": "/etc"})).is_err(), "a folder outside the roots is refused");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Each command takes only the file parameters it is listed with, at the top level; a nested file key is refused for every command.
    #[test]
    fn each_command_takes_only_its_listed_file_parameters() {
        let dir = std::env::temp_dir().join(format!("loopcraft-automation-{}-inventory", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let roots = Roots::required(std::slice::from_ref(&dir), std::slice::from_ref(&dir)).unwrap();
        assert!(check(&roots, "file.open", &json!({"path": &dir})).is_ok(), "a listed path");
        assert!(check(&roots, "mixer.layout", &json!({"layout": "wide", "path": &dir})).is_err(), "a command that takes no file refuses a top-level path");
        assert!(check(&roots, "browser.list", &json!({"path": &dir, "out": &dir})).is_err(), "a listing takes no output folder");
        assert!(check(&roots, "audio.batch", &json!({"folder": &dir, "out": &dir})).is_ok(), "a batch takes its folders");
        assert!(check(&roots, "file.importMidi", &json!({"path": &dir, "soundfont": &dir})).is_ok(), "a MIDI import takes a SoundFont");
        assert!(check(&roots, "browser.removeFolder", &json!({"path": &dir})).is_ok(), "a folder in the roots may be removed");
        assert!(
            check(&roots, "browser.removeFolder", &json!({"path": &dir, "items": [{"folder": "/etc"}]})).is_err(),
            "a nested file key in a removal is refused"
        );
        assert!(check(&roots, "mixer.layout", &json!({"layout": "wide", "nested": {"path": "/etc"}})).is_err(), "a nested path is refused for any command");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A confined agent may search its library and clear an impulse response with an empty `sample`, but an empty path that
    /// names a file is still refused.
    #[test]
    fn a_confined_agent_may_search_and_clear_an_impulse_response() {
        let dir = std::env::temp_dir().join(format!("loopcraft-automation-{}-empty-path", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let roots = Roots::required(std::slice::from_ref(&dir), std::slice::from_ref(&dir)).unwrap();
        assert!(check(&roots, "browser.search", &json!({"query": "kick"})).is_ok());
        let mut direct = Scoped::new(Box::new(Headless(Session::default())), roots.clone(), std::slice::from_ref(&dir), std::slice::from_ref(&dir)).unwrap();
        assert!(direct.call("browser.search", &json!({"query": "kick"})).is_err(), "a direct search is refused");
        assert!(check(&roots, "mixer.effect", &json!({"insert": 1, "slot": 0, "sample": ""})).is_ok());
        assert_eq!(absolute(&json!({"sample": ""}))["sample"], json!(""), "an empty sample stays empty");
        assert!(check(&roots, "mixer.effect", &json!({"insert": 1, "slot": 0, "sample": "/etc/ir.wav"})).is_err());
        assert!(check(&roots, "file.recover", &json!({})).is_err(), "recovery stays with the user");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// They act on files in the user's data folder, for which there is no grant.
    #[test]
    fn work_to_recover_is_left_to_the_user() {
        loopcraft_engine::scope::isolate();
        let dir = std::env::temp_dir().join(format!("loopcraft-automation-{}-recovery-grants", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (granted, data) = (dir.join("granted"), dir.join("data"));
        std::fs::create_dir_all(&granted).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        loopcraft_engine::autosave::set_data_dir(data.clone());
        // One that an earlier LoopCraft left would be moved as well.
        let copy = data.join("autosave.loopproj");
        std::fs::write(&copy, serde_json::to_vec(&*Session::default().project).unwrap()).unwrap();
        let roots = Roots::required(std::slice::from_ref(&granted), std::slice::from_ref(&granted)).unwrap();
        let guard = roots.clone();
        let mut backends: [Box<dyn Backend>; 2] = [
            Box::new(Scoped::new(Box::new(Headless(Session::default())), roots, &[granted], &[]).unwrap()),
            Box::new(Headless(Session::default().with_command_guard(move |id, params| check(&guard, id, params).map_err(loopcraft_engine::Error::BadParam)))),
        ];
        for backend in &mut backends {
            for command in ["file.recover", "file.discardRecovery"] {
                let refused = backend.call("engine.execute", &json!({"command": command, "params": {}})).unwrap_err();
                assert!(refused.contains("grants"), "{command}: {refused}");
            }
        }
        let left: Vec<_> = std::fs::read_dir(&data).unwrap().map(|file| file.unwrap().path()).collect();
        assert!(left == [copy] && loopcraft_engine::autosave::recovery().is_some(), "{left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The running app, which answers with what it was sent.
    struct App;

    impl Backend for App {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
            Ok(json!([method, params]))
        }
    }

    /// Every file in `dir`, with what is in it.
    fn contents(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let paths = std::fs::read_dir(dir).unwrap().map(|file| file.unwrap().path());
        let mut files: Vec<_> =
            paths.flat_map(|path| if path.is_dir() { contents(&path) } else { vec![(path.clone(), std::fs::read(path).unwrap())] }).collect();
        files.sort();
        files
    }

    /// With a project in it whose sample was edited, or one in the folder that may be written to.
    #[test]
    fn a_folder_that_may_only_be_read_stays_as_it_is() {
        loopcraft_engine::scope::isolate();
        let dir = std::env::temp_dir().join(format!("loopcraft-automation-{}-write-grants", std::process::id()));
        // (Opened: a recovery copy, which is in the user's data folder.)
        for (command, params) in
            [("audio.commit", json!({})), ("audio.apply", json!({"op": "reverse"})), ("audio.edit", json!({"open": false})), ("file.open", json!({}))]
        {
            for bridged in [true, false] {
                for project_in in ["read", "write"] {
                    let case = format!("{command}, bridged: {bridged}, project in: {project_in}");
                    let _ = std::fs::remove_dir_all(&dir);
                    let (read, write) = (dir.join("read"), dir.join("write"));
                    std::fs::create_dir_all(read.join("data")).unwrap();
                    std::fs::create_dir_all(&write).unwrap();
                    loopcraft_engine::autosave::set_data_dir(read.join("data"));
                    std::fs::write(read.join("a.wav"), silent_wav()).unwrap();
                    let song = dir.join(project_in).join("song.loopproj");
                    let mut user = Session::default();
                    user.execute("channel.add", &json!({"kind": "sampler", "sample": read.join("a.wav")})).unwrap();
                    user.execute("file.save", &json!({"path": song})).unwrap();
                    user.execute("transport.tempo", &json!({"bpm": 133})).unwrap();
                    assert!(user.autosave().unwrap());
                    let copy = std::fs::read_dir(read.join("data")).unwrap().map(|file| file.unwrap().path()).find(|path| path.is_file()).unwrap();

                    let (from, to) = ([read.clone(), write.clone()], [write.clone()]);
                    let roots = Roots::required(&from, &to).unwrap();
                    let guard = roots.clone();
                    let mut agent: Box<dyn Backend> = if bridged {
                        Box::new(Scoped::new(Box::new(Headless(Session::default())), roots, &from, &to).unwrap())
                    } else {
                        let session = Session::held(roots);
                        Box::new(Headless(session.with_command_guard(move |id, params| check(&guard, id, params).map_err(loopcraft_engine::Error::BadParam))))
                    };
                    let mut run = |command: &str, params: Value| agent.call("engine.execute", &json!({"command": command, "params": params}));
                    run("file.open", json!({"path": song})).unwrap();
                    let channel = user.project.channels.len() - 1;
                    run("audio.edit", json!({"channel": channel})).unwrap();
                    run("audio.op", json!({"op": "reverse"})).unwrap();
                    let before = (contents(&read), contents(&write));
                    let recovery = command == "file.open";
                    let answer = run(command, if recovery { json!({"path": copy}) } else { params.clone() });
                    let allowed = project_in == "write" && !recovery;
                    assert_eq!(answer.is_ok(), allowed, "{case}: {answer:?}");
                    assert!(contents(&read) == before.0, "{case}");
                    assert_eq!(contents(&write) != before.1, allowed, "{case}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A short silent 16-bit mono WAV, for the sample editor to work on.
    fn silent_wav() -> Vec<u8> {
        let mut wav = b"RIFF".to_vec();
        wav.extend(236u32.to_le_bytes());
        wav.extend(b"WAVEfmt ");
        for n in [16u32, 0x0001_0001, 44_100, 88_200, 0x0010_0002] {
            wav.extend(n.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend(200u32.to_le_bytes());
        wav.resize(244, 0);
        wav
    }

    /// An app too old to hold what it runs to the write roots would run it unchecked: it must
    /// be sent nothing that it knows.
    #[test]
    fn commands_clicks_keys_and_screenshots_go_with_the_write_roots() {
        let folder = [std::env::temp_dir()];
        let mut scoped = Scoped::new(Box::new(App), Roots::required(&folder, &folder).unwrap(), &folder, &folder).unwrap();
        let params = json!({"id": "confirm.save"});
        for tool in crate::tools().iter().filter(|tool| tool.method.starts_with("ui.")) {
            let sent = scoped.call(tool.method, &params).unwrap();
            let held = json!(["ui.actWithin", {"method": tool.method, "params": params, "read_roots": folder, "write_roots": folder}]);
            assert_eq!(sent, if tool.name == "ui_widgets" { json!([tool.method, params]) } else { held }, "{}", tool.name);
        }
        for request in [json!({"command": "audio.commit", "params": {}}), json!({"command": "audio.commit"})] {
            let sent = scoped.call("engine.execute", &request).unwrap();
            assert_eq!(sent, json!(["engine.actWithin", {"command": "audio.commit", "params": {}, "read_roots": folder, "write_roots": folder}]));
        }
    }

    /// The bridge and the app each have a working directory.
    #[test]
    fn a_relative_path_is_sent_as_it_was_checked() {
        let folder = [std::env::current_dir().unwrap()];
        let mut scoped = Scoped::new(Box::new(App), Roots::required(&folder, &folder).unwrap(), &folder, &folder).unwrap();
        let sent = scoped.call("ui.screenshot", &json!({"path": "shot.png"})).unwrap();
        assert_eq!((&sent[0], &sent[1]["params"]), (&json!("ui.actWithin"), &json!({"path": folder[0].join("shot.png")})));
        let sent = scoped.call("engine.execute", &json!({"command": "audio.batch", "params": {"folder": "a", "out": "b", "ops": ["mono"]}})).unwrap();
        assert_eq!(sent[1]["params"], json!({"folder": folder[0].join("a"), "out": folder[0].join("b"), "ops": ["mono"]}));
    }

    /// A project in the read root can name files anywhere: they do not get into what is written.
    #[test]
    fn a_project_brings_in_no_file_from_outside_the_read_root() {
        loopcraft_engine::scope::isolate();
        let dir = std::env::temp_dir().join(format!("loopcraft-automation-{}-read-grants", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (read, write, other) = (dir.join("read"), dir.join("write"), dir.join("other"));
        let mut user = Session::default();
        for folder in [&read, &write, &other] {
            std::fs::create_dir_all(folder).unwrap();
        }
        for (folder, name) in [(&read, "near.wav"), (&other, "far.wav")] {
            std::fs::write(folder.join(name), silent_wav()).unwrap();
            user.execute("channel.add", &json!({"kind": "sampler", "sample": folder.join(name)})).unwrap();
        }
        let song = read.join("song.loopproj");
        user.execute("file.save", &json!({"path": song})).unwrap();
        let (from, to) = ([read.clone()], [write.clone()]);
        let roots = Roots::required(&from, &to).unwrap();
        let guard = roots.clone();
        let headless = Session::held(roots.clone());
        let headless = headless.with_command_guard(move |id, params| check(&guard, id, params).map_err(loopcraft_engine::Error::BadParam));
        // Over the bridge, once in the project the agent opens, and once in the one the user has open.
        let bridge = |app: Session| Scoped::new(Box::new(Headless(app)), roots.clone(), &from, &to).unwrap();
        let backends: [(&str, Box<dyn Backend>); 3] =
            [("headless", Box::new(Headless(headless))), ("bridge", Box::new(bridge(Session::default()))), ("open", Box::new(bridge(user)))];
        for (name, mut agent) in backends {
            let mut run = |command: &str, params: Value| agent.call("engine.execute", &json!({"command": command, "params": params})).unwrap();
            if name != "open" {
                let opened = run("file.open", json!({"path": song}));
                assert!(opened["warnings"].to_string().contains("far.wav is outside the read roots"), "{name}: {opened}");
            }
            let data = write.join(name);
            let copied = run("file.exportData", json!({"path": data}));
            assert_eq!(copied, json!({"copied": [data.join("near.wav")], "missing": [other.join("far.wav")]}), "{name}");
            let zipped = run("file.exportZip", json!({"path": write.join(format!("{name}.zip"))}));
            assert!(zipped["samples"] == 1 && zipped["warnings"].to_string().contains("far.wav is outside the read roots"), "{name}: {zipped}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_preset_is_held_to_the_read_roots() {
        loopcraft_engine::scope::isolate();
        let dir = std::env::temp_dir().join(format!("loopcraft-automation-{}-preset-grants", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (read, other) = (dir.join("read"), dir.join("other"));
        std::fs::create_dir_all(&read).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        loopcraft_engine::autosave::set_data_dir(read.join("data"));
        std::fs::write(read.join("a.wav"), silent_wav()).unwrap();
        let mut session = Session::default();
        for (name, sample) in [("Near", read.join("a.wav")), ("Far", other.join("a.wav")), ("Shared", other.join("a.wav"))] {
            session.execute("channel.add", &json!({"kind": "sampler", "sample": sample})).unwrap();
            session.execute("preset.save", &json!({"name": name})).unwrap();
        }
        session.execute("mixer.addEffect", &json!({"insert": 1, "kind": "reverb"})).unwrap();
        for name in ["Mine", "Shared"] {
            session.execute("preset.save", &json!({"insert": 1, "slot": 0, "name": name})).unwrap();
        }
        let grants = |folder: &PathBuf| Roots::required(std::slice::from_ref(folder), std::slice::from_ref(folder)).unwrap();
        // The running app has no grants of its own: the bridge's go with what it is asked.
        let bridge = |folder: &PathBuf| {
            let mut app = Session::default();
            app.execute("channel.add", &json!({"kind": "sampler", "sample": read.join("a.wav")})).unwrap();
            Scoped::new(Box::new(Headless(app)), grants(folder), std::slice::from_ref(folder), std::slice::from_ref(folder)).unwrap()
        };
        let run = |backend: &mut Scoped, command: &str, params: Value| backend.call("engine.execute", &json!({"command": command, "params": params}));
        let (mut near, mut elsewhere) = (bridge(&read), bridge(&other));

        for (command, key) in [("channel.add", "preset"), ("preset.apply", "name")] {
            run(&mut near, command, json!({key: "near"})).unwrap();
            let refused = run(&mut near, command, json!({key: "Far"})).unwrap_err();
            assert!(refused.contains("outside"), "{command}, its sample: {refused}");
        }
        // The sampler's preset of the same name plays a file outside; only the reverb's is loaded.
        run(&mut near, "mixer.addEffect", json!({"insert": 1, "kind": "reverb", "preset": "Shared"})).unwrap();
        run(&mut near, "preset.apply", json!({"insert": 1, "slot": 0, "name": "Shared"})).unwrap();
        for (command, params) in [
            ("mixer.addEffect", json!({"insert": 1, "kind": "reverb", "preset": "Mine"})),
            ("audio.op", json!({"op": "effect", "kind": "reverb", "preset": "Mine"})),
            ("audio.apply", json!({"op": "effect", "kind": "reverb", "preset": "Mine"})),
        ] {
            let refused = run(&mut elsewhere, command, params).unwrap_err();
            assert!(refused.contains("outside"), "{command}, the preset file: {refused}");
        }
        run(&mut elsewhere, "mixer.addEffect", json!({"insert": 1, "kind": "delay", "preset": "Slapback"})).unwrap();

        // A headless session holds the same commands to its own grants.
        let mut headless = Session::held(grants(&other));
        assert!(headless.execute("mixer.addEffect", &json!({"insert": 1, "kind": "reverb", "preset": "Mine"})).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
