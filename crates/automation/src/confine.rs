//! Which files each command and tool reaches, and the check that keeps them inside the roots.
//!
//! A command names its files in `params` (`path`, `sample`, `soundfont`, `folder`, `out`). [`vet`]
//! judges a command by id before it runs: every path it reads must lie in the read root and every
//! path it writes in the write root. A command that is not listed but names a file (a key of
//! [`FILE_KEYS`], at any depth of its parameters) is refused rather than let through, so a command
//! added later fails closed until it is listed. A command that writes where the project or the
//! application decides rather than where the caller says is refused ([`UNCONFINED`]).

use std::path::Path;

use serde_json::Value;

use crate::roots::{Access, AutomationRoots};

/// Parameter names that hold a file or folder.
const FILE_KEYS: &[&str] = &["path", "sample", "soundfont", "folder", "out", "file", "files", "dir", "output"];

/// Commands that read or write the files their listed parameters name: `(command, [(key, access)])`.
const FILES: &[(&str, &[(&str, Access)])] = &[
    ("file.open", &[("path", Access::Read)]),
    ("file.openZip", &[("path", Access::Read)]),
    ("file.save", &[("path", Access::Write)]),
    ("file.saveAs", &[("path", Access::Write)]),
    ("file.exportZip", &[("path", Access::Write)]),
    ("file.exportData", &[("path", Access::Write)]),
    ("file.export", &[("path", Access::Write)]),
    ("file.exportFlac", &[("path", Access::Write)]),
    ("file.exportMp3", &[("path", Access::Write)]),
    ("file.exportOgg", &[("path", Access::Write)]),
    ("file.exportStems", &[("path", Access::Write)]),
    ("file.exportMidi", &[("path", Access::Write)]),
    ("file.importMidi", &[("path", Access::Read), ("soundfont", Access::Read)]),
    ("file.midiInfo", &[("path", Access::Read)]),
    ("file.importSample", &[("path", Access::Read)]),
    ("channel.add", &[("sample", Access::Read)]),
    ("channel.sample", &[("path", Access::Read)]),
    ("channel.loadState", &[("path", Access::Read)]),
    ("channel.saveState", &[("path", Access::Write)]),
    ("mixer.loadState", &[("path", Access::Read)]),
    ("mixer.saveState", &[("path", Access::Write)]),
    ("pads.load", &[("path", Access::Read)]),
    ("pads.fromFolder", &[("path", Access::Read)]),
    ("browser.addFolder", &[("path", Access::Read)]),
    ("browser.removeFolder", &[]),
    ("browser.list", &[("path", Access::Read)]),
    ("browser.preview", &[("path", Access::Read)]),
    ("script.check", &[("path", Access::Read)]),
    ("script.run", &[("path", Access::Read)]),
    ("audio.batch", &[("folder", Access::Read), ("out", Access::Write)]),
];

/// Commands that write where the project or the application decides, not where the caller says:
/// next to the open project (a new version, rendered audio, an edited sample) or into the
/// application's own folders. They are not available to an agent confined to folders.
const UNCONFINED: &[&str] = &["file.saveNewVersion", "audio.commit"];

/// Whether `path` (a string a command was given) is one the caller may `access`.
fn allowed(roots: &AutomationRoots, path: &str, access: Access) -> Result<(), String> {
    roots.check(path, access)
}

/// Refuses `command` when it reaches a file outside `roots`; `Ok` when every file it names is inside.
pub fn vet(roots: &AutomationRoots, command: &str, params: &Value) -> Result<(), String> {
    if UNCONFINED.contains(&command) {
        return Err(format!("automation path rejected: {command} writes where the project decides, not where a root allows"));
    }
    let Some((_, keys)) = FILES.iter().find(|(id, _)| *id == command) else {
        return match file_key(params, 0) {
            Some(key) => Err(format!("automation path rejected: {command} names a file ({key}) and is not available under automation roots")),
            None => Ok(()),
        };
    };
    for (key, access) in *keys {
        match params.get(*key) {
            None | Some(Value::Null) => {}
            Some(Value::String(path)) => allowed(roots, path, *access)?,
            Some(_) => return Err(format!("automation path rejected: {key} must be a path string")),
        }
    }
    // Unpacking a package makes `<name>_unpacked` beside it: that folder is a write.
    if command == "file.openZip"
        && let Some(path) = params.get("path").and_then(Value::as_str)
    {
        let stem = Path::new(path).file_stem().and_then(|n| n.to_str()).unwrap_or("package");
        let folder = Path::new(path).with_file_name(format!("{stem}_unpacked"));
        allowed(roots, &folder.to_string_lossy(), Access::Write)?;
    }
    // A save with no extension adds its own, which a link of that name could point elsewhere.
    let added = match command {
        "file.save" | "file.saveAs" => Some(loopcraft_engine::PROJECT_EXTENSION),
        "channel.saveState" => Some(loopcraft_engine::CHANNEL_STATE_EXTENSION),
        "mixer.saveState" => Some(loopcraft_engine::MIXER_STATE_EXTENSION),
        _ => None,
    };
    if let (Some(extension), Some(path)) = (added, params.get("path").and_then(Value::as_str))
        && Path::new(path).extension().is_none()
    {
        allowed(roots, &format!("{path}.{extension}"), Access::Write)?;
    }
    // Saving without a path saves where the project was opened from, which may be outside the write root.
    if matches!(command, "file.save") && !params.get("path").is_some_and(Value::is_string) {
        return Err("automation path rejected: file.save needs a path under the write root".into());
    }
    // A file named by a key the table does not list is held to the same rule as an unlisted command.
    if let Some(extra) = unlisted_key(params, keys) {
        return Err(format!("automation path rejected: {command} names a file ({extra}) it is not listed to take"));
    }
    Ok(())
}

/// The first file-holding key of `params` (at any depth) when a value is there to use.
fn file_key(params: &Value, depth: usize) -> Option<&str> {
    if depth > 16 {
        return Some("(too deep)");
    }
    match params {
        Value::Object(map) => map.iter().find_map(|(key, value)| {
            let named = FILE_KEYS.contains(&key.as_str()) && !value.is_null();
            if named { Some(key.as_str()) } else { file_key(value, depth + 1) }
        }),
        Value::Array(list) => list.iter().find_map(|value| file_key(value, depth + 1)),
        _ => None,
    }
}

/// A file-holding key of `params` that `listed` does not cover.
fn unlisted_key<'a>(params: &'a Value, listed: &[(&str, Access)]) -> Option<&'a str> {
    let Value::Object(map) = params else { return file_key(params, 0) };
    map.iter().find_map(|(key, value)| {
        if listed.iter().any(|(k, _)| *k == key) {
            // Its own value is checked above; a path hidden below it is not a path the command takes.
            return file_key(value, 1);
        }
        if FILE_KEYS.contains(&key.as_str()) && !value.is_null() { Some(key.as_str()) } else { file_key(value, 1) }
    })
}

/// Refuses a control-protocol call that reaches a file outside `roots`. `engine.execute` is judged
/// by its command; `ui.screenshot` writes its `path`.
pub fn vet_method(roots: &AutomationRoots, method: &str, params: &Value) -> Result<(), String> {
    match method {
        "engine.execute" => {
            let command = params.get("command").and_then(Value::as_str).unwrap_or_default();
            vet(roots, command, params.get("params").unwrap_or(&Value::Null))
        }
        "ui.screenshot" => match params.get("path").and_then(Value::as_str) {
            Some(path) => allowed(roots, path, Access::Write),
            None => Err("automation path rejected: ui.screenshot needs a path under the write root".into()),
        },
        _ => file_key(params, 0)
            .map_or(Ok(()), |key| Err(format!("automation path rejected: {method} names a file ({key}) and is not available under automation roots"))),
    }
}
