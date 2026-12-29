//! User presets: the settings of an instrument or an effect saved under a name, one small JSON
//! file each, `presets/<plugin id>/<name>.json` in the user data folder. A file names its
//! parameters by id, so it still loads after the plugin's table has changed: values are brought
//! into range, parameters the plugin no longer has are ignored and new ones stay at their
//! defaults. A preset of a plugin that plays a file keeps the file's path too.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use craft_mcp::roots::{Access, Roots};
use loopcraft_project::{Plugin, PluginKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{Command, cmd, flag, index, missing, text};
use crate::scope::Scoped;
use crate::{Error, Result, Session, autosave, presets};

pub const COMMANDS: &[Command] = &[
    cmd("preset.save", "Save preset…", "", "", "name, channel? — or — insert?, slot (an effect); a preset of yours with that name is replaced", save),
    cmd("preset.delete", "Delete preset", "", "", "kind (plugin id), name (one of yours)", delete),
    cmd("preset.rename", "Rename preset", "", "", "kind (plugin id), from (one of yours), name (the new one)", rename),
];

/// Longest preset name, and the most presets listed of one plugin.
const MAX_NAME: usize = 64;
const MAX_LISTED: usize = 1000;

/// What a preset file holds.
#[derive(Serialize, Deserialize)]
struct Saved {
    kind: PluginKind,
    /// Parameter id to value.
    #[serde(default)]
    params: BTreeMap<String, f32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    sample: String,
    /// The pads' files of a Drum Pads kit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    samples: Vec<String>,
}

/// The presets on disk as last listed, with the folder they were listed from (tests and
/// portable installs move it): asking costs a clone, not a walk through the folder.
#[derive(Default)]
struct Listed {
    presets: Option<(PathBuf, Vec<(PluginKind, String)>)>,
    revision: u64,
}

static LISTED: Scoped<Listed> = Scoped::new();

/// Bumped whenever a preset is saved, renamed or deleted: what lists them compares it.
pub fn revision() -> u64 {
    LISTED.with(|listed| listed.revision)
}

fn folder() -> Result<PathBuf> {
    Ok(autosave::data_dir().ok_or_else(|| Error::Io("no user data folder to keep presets in".into()))?.join("presets"))
}

/// Every user preset, by plugin and then by name.
pub fn all() -> Vec<(PluginKind, String)> {
    let Ok(folder) = folder() else { return Vec::new() };
    if let Some(presets) = LISTED.with(|listed| listed.presets.as_ref().filter(|(of, _)| *of == folder).map(|(_, presets)| presets.clone())) {
        return presets;
    }
    let mut presets = Vec::new();
    for kind in PluginKind::ALL {
        let files = std::fs::read_dir(folder.join(kind.id())).into_iter().flatten().flatten().map(|entry| entry.path());
        let mut names: Vec<String> = files
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .filter_map(|path| Some(path.file_stem()?.to_str()?.to_string()))
            .filter(|name| file(*kind, name).is_ok())
            .take(MAX_LISTED)
            .collect();
        names.sort_by_key(|name| name.to_lowercase());
        presets.extend(names.into_iter().map(|name| (*kind, name)));
    }
    LISTED.with(|listed| listed.presets = Some((folder, presets.clone())));
    presets
}

/// The user's presets of one plugin kind, by name.
pub fn of(kind: PluginKind) -> Vec<String> {
    all().into_iter().filter(|(of, _)| *of == kind).map(|(_, name)| name).collect()
}

/// Finds an unambiguous preset by name on disk, even if the browser listing is older.
pub fn find(kind: PluginKind, name: &str) -> Option<String> {
    previous(kind, name.trim()).ok().flatten()
}

/// Checks the destination for the save dialog. Only a successful scan can verify a new name.
pub fn would_replace(kind: PluginKind, name: &str) -> Result<bool> {
    save_target(kind, name, &file(kind, name)?).map(|old| old.is_some())
}

fn changed() {
    LISTED.with(|listed| {
        listed.presets = None;
        listed.revision += 1;
    });
}

/// The file of the preset `name` of `kind`.
fn file(kind: PluginKind, name: &str) -> Result<PathBuf> {
    Ok(folder()?.join(kind.id()).join(format!("{}.json", file_name(name, "a preset")?)))
}

/// `name` trimmed, when it can be the name of a file of the user's (`what` it names: "a preset").
/// A name is a file name, never a path: one that would lead out of its folder, or that no file
/// system takes, is refused.
pub(crate) fn file_name<'a>(name: &'a str, what: &str) -> Result<&'a str> {
    let name = name.trim();
    let stem = name.split('.').next().unwrap_or_default().to_ascii_lowercase();
    // The device names Windows keeps for itself, whatever follows their dot.
    let device = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    let unfit = |c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c);
    if name.is_empty() || name.chars().count() > MAX_NAME || name.starts_with('.') || name.ends_with('.') || name.contains(unfit) || device {
        return Err(Error::BadParam(format!(
            "'{name}' cannot name {what}: use up to {MAX_NAME} characters, none of / \\ : * ? \" < > |, not starting or ending with a dot"
        )));
    }
    Ok(name)
}

fn kind_of(p: &Value) -> Result<PluginKind> {
    let id = text(p, "kind").ok_or_else(|| Error::BadParam("'kind' (a plugin id) is required".into()))?;
    PluginKind::from_id(id).ok_or_else(|| Error::BadParam(format!("unknown plugin kind '{id}'")))
}

/// A name for a preset of the user's: any that no factory preset of the plugin has.
fn name_of(kind: PluginKind, p: &Value) -> Result<&str> {
    let name = text(p, "name").map(str::trim).ok_or_else(|| Error::BadParam("'name' is required".into()))?;
    if presets::of(kind).any(|factory| factory.name.eq_ignore_ascii_case(name)) {
        return Err(Error::BadParam(format!("'{name}' is a factory preset of {}: give yours another name", kind.label())));
    }
    Ok(name)
}

fn own(kind: PluginKind, name: &str) -> Result<String> {
    existing(kind, name, true)?.ok_or_else(|| Error::NotFound(format!("{} has no preset of yours called '{name}'", kind.label())))
}

fn io(path: &std::path::Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::Io(format!("{}: {e}", path.display()))
}

/// The browser listing can outlive a second file being renamed outside the app. Check
/// just this plugin on disk so a retry sees the repair and never chooses between two copies.
fn previous(kind: PluginKind, name: &str) -> Result<Option<String>> {
    existing(kind, name, false)
}

/// A volume may treat names as aliases even when our ASCII comparison does not.
fn save_target(kind: PluginKind, name: &str, path: &Path) -> Result<Option<String>> {
    if let Some(previous) = previous(kind, name)? {
        return Ok(Some(previous));
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok((!meta.is_dir()).then(|| name.trim().to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(path)(e)),
    }
}

/// Operations on an existing preset can use its exact spelling to distinguish two files.
/// A replacement still needs one unambiguous file, even if one spelling matches exactly.
fn existing(kind: PluginKind, name: &str, prefer_exact: bool) -> Result<Option<String>> {
    let name = name.trim();
    let dir = folder()?.join(kind.id());
    let mut found = None;
    let mut ambiguous = false;
    let entries = match std::fs::read_dir(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other.map_err(io(&dir))?,
    };
    for entry in entries {
        let entry = entry.map_err(io(&dir))?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Some(own) = path.file_stem().and_then(|stem| stem.to_str())
            && own.eq_ignore_ascii_case(name)
            // A directory can block the write, but it is not a second preset.
            && !entry.file_type().map_err(io(&path))?.is_dir()
        {
            if prefer_exact && own == name {
                return Ok(Some(own.to_string()));
            }
            ambiguous |= found.replace(own.to_string()).is_some();
        }
    }
    if ambiguous {
        return Err(Error::BadParam(format!("More than one preset is called '{name}'. Give the files distinct names in the presets folder.")));
    }
    Ok(found)
}

/// Serialize mutations of a plugin's presets, including names that only differ by case.
fn mutation_lock(kind: PluginKind) -> Result<Option<craft_atomic::WriteLock>> {
    let folder = folder()?;
    let at = folder.join(kind.id());
    match craft_atomic::WriteLock::hold(&folder.join(".locks"), &at) {
        Ok(lock) => Ok(Some(lock)),
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Ok(None),
        Err(e) => Err(io(&at)(e)),
    }
}

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    save_with(s, p, write_preset)
}

fn write_preset(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    if !replace {
        return craft_atomic::write_new(path, bytes);
    }
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "cannot replace a linked or moved preset");
    let expected = path.parent().ok_or_else(invalid)?.canonicalize()?.join(path.file_name().ok_or_else(invalid)?);
    craft_atomic::atomic_write_checked(
        path,
        |file| file.write_all(bytes),
        |target| {
            if target == expected && std::fs::symlink_metadata(target)?.is_file() { Ok(()) } else { Err(invalid()) }
        },
    )
}

/// On some volumes two spellings name one directory entry. A second file is a conflict,
/// even if it is a hard link to the first. Only a confirmed alias may use replacement.
fn retire_after_save(kind: PluginKind, name: &str, old: &str, path: &Path) -> Result<Option<(PathBuf, Vec<u8>)>> {
    let old_path = file(kind, old)?;
    let original = std::fs::symlink_metadata(&old_path).map_err(io(&old_path))?;
    if !original.is_file() {
        return Err(Error::BadParam(format!("'{old}' is not a regular preset file")));
    }

    match std::fs::symlink_metadata(path) {
        Ok(target) if target.is_dir() => {}
        Ok(target) => {
            #[cfg(unix)]
            let same = {
                use std::os::unix::fs::MetadataExt;
                original.dev() == target.dev() && original.ino() == target.ino()
            };
            #[cfg(not(unix))]
            let same = target.is_file() && old_path.canonicalize().map_err(io(&old_path))? == path.canonicalize().map_err(io(path))?;
            if target.is_file() && same && previous(kind, name)?.as_deref() == Some(old) {
                return Ok(None);
            }
            return Err(Error::BadParam(format!("A different file already uses the preset name '{name}'.")));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(path)(e)),
    }

    let contents = crate::read_file(&old_path).map_err(io(&old_path))?;
    Ok(Some((old_path, contents)))
}

fn save_with(s: &mut Session, p: &Value, write: impl FnOnce(&Path, &[u8], bool) -> std::io::Result<()>) -> Result<Value> {
    let plugin = if p.get("slot").is_some() {
        let (insert, slot) = (index(p, "insert", s.insert)?, index(p, "slot", 0)?);
        let track = s.project.mixer.get(insert).ok_or_else(|| missing("mixer track", insert))?;
        &track.effects.get(slot).ok_or_else(|| missing("effect slot", slot))?.plugin
    } else {
        let channel = index(p, "channel", s.channel)?;
        &s.project.channels.get(channel).ok_or_else(|| missing("channel", channel))?.plugin
    };
    let (kind, name) = (plugin.kind, name_of(plugin.kind, p)?);
    let path = file(kind, name)?;
    let params = kind.params().iter().enumerate().map(|(i, d)| (d.id.to_string(), plugin.get(i))).collect();
    let pads = if kind == PluginKind::DrumPads { plugin.samples.clone() } else { Vec::new() };
    let saved = Saved { kind, params, sample: if kind.takes_sample() { plugin.sample.clone() } else { String::new() }, samples: pads };
    let json = serde_json::to_vec_pretty(&saved).map_err(|e| Error::Io(e.to_string()))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io(&path))?;
    }
    let _lock = mutation_lock(kind)?;
    let replaced = save_target(kind, name, &path)?;
    if flag(p, "replace")? == Some(false) && replaced.is_some() {
        return Err(Error::BadParam(format!("A preset called '{name}' now exists. Confirm replacement before saving.")));
    }
    let retire = match replaced.as_deref() {
        Some(old) if old != name => retire_after_save(kind, name, old, &path)?,
        _ => None,
    };
    // The rename may have succeeded even if flushing the directory failed.
    let result = write(&path, &json, replaced.is_some() && retire.is_none());
    changed();
    result.map_err(io(&path))?;
    if let Some((old, contents)) = retire {
        // A program outside this lock could have saved over the old spelling meanwhile.
        match crate::read_file(&old) {
            Ok(current) if current == contents => std::fs::remove_file(&old).map_err(io(&old))?,
            Ok(_) => return Err(Error::Io(format!("{} changed during the save. Both presets were kept.", old.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(&old)(e)),
        }
    }
    Ok(json!({"kind": kind.id(), "name": name, "replaced": replaced.is_some()}))
}

fn delete(_: &mut Session, p: &Value) -> Result<Value> {
    let kind = kind_of(p)?;
    let _lock = mutation_lock(kind)?;
    let name = own(kind, text(p, "name").unwrap_or_default())?;
    let path = file(kind, &name)?;
    std::fs::remove_file(&path).map_err(io(&path))?;
    changed();
    Ok(Value::Null)
}

fn rename(_: &mut Session, p: &Value) -> Result<Value> {
    let kind = kind_of(p)?;
    let _lock = mutation_lock(kind)?;
    let from = own(kind, text(p, "from").unwrap_or_default())?;
    let name = name_of(kind, p)?;
    if previous(kind, name)?.is_some_and(|taken| taken != from) {
        return Err(Error::BadParam(format!("{} already has a preset of yours called '{name}'", kind.label())));
    }
    let (old, new) = (file(kind, &from)?, file(kind, name)?);
    std::fs::rename(&old, &new).map_err(io(&old))?;
    changed();
    Ok(json!({"kind": kind.id(), "name": name}))
}

/// Points `plugin` at the files `saved` names. A preset that names none leaves the ones that are loaded.
fn take_files(plugin: &mut Plugin, saved: &Saved) {
    if !saved.sample.is_empty() {
        plugin.sample.clone_from(&saved.sample);
    }
    if saved.samples.iter().any(|path| !path.is_empty()) {
        plugin.samples.clear();
        for (pad, path) in saved.samples.iter().enumerate() {
            plugin.set_pad(pad, path);
        }
    }
}

/// Resets `plugin` to its defaults and applies the user's preset `name` of its kind (`preset.apply`
/// looks among the factory presets first). With `roots`, the preset's file is checked against them
/// before it is opened, and the files it plays before the plugin takes them.
pub(crate) fn load(plugin: &mut Plugin, name: &str, roots: Option<&Roots>) -> Result<()> {
    let kind = plugin.kind;
    let Some(own) = existing(kind, name, true)? else {
        let known: Vec<String> = presets::of(kind).map(|factory| factory.name.to_string()).chain(of(kind)).collect();
        return Err(Error::NotFound(format!("{} has no preset '{name}' (it has: {})", kind.label(), known.join(", "))));
    };
    let path = file(kind, &own)?;
    let allow = |path: &Path| match roots {
        Some(roots) => roots.check(path, Access::Read).map(drop).map_err(|e| Error::BadParam(e.to_string())),
        None => Ok(()),
    };
    allow(&path)?;
    let unfit = |why: String| Error::Io(format!("{} is not a {} preset: {why}", path.display(), kind.label()));
    let saved: Saved = serde_json::from_slice(&crate::read_file(&path).map_err(io(&path))?).map_err(|e| unfit(e.to_string()))?;
    if saved.kind != kind {
        return Err(unfit(format!("it was saved from {}", saved.kind.label())));
    }
    let mut named = Plugin::new(kind);
    take_files(&mut named, &saved);
    named.files().try_for_each(|file| allow(Path::new(file)))?;
    plugin.reset();
    take_files(plugin, &saved);
    // By id: what the plugin no longer has is passed over, and `set` brings the rest into range.
    for (id, value) in &saved.params {
        plugin.set_by_id(id, *value);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test: the presets on disk are process-global state. It keeps to plugins whose presets
    /// no other test counts.
    #[test]
    fn presets_are_saved_listed_applied_renamed_and_deleted_and_old_files_still_load() {
        let mut s = Session::default();
        let run = |s: &mut Session, id: &str, p: Value| s.execute(id, &p);
        let pluck = folder().unwrap().join("pluck");
        let _ = std::fs::remove_dir_all(&pluck);
        changed();
        s.execute("channel.add", &json!({"kind": "pluck"})).unwrap();
        s.execute("channel.param", &json!({"param": "decay", "value": 0.33})).unwrap();
        let (revision, listed) = (s.revision, super::revision());

        let saved = run(&mut s, "preset.save", json!({"name": " My Harp "})).unwrap();
        assert_eq!(saved, json!({"kind": "pluck", "name": "My Harp", "replaced": false}));
        assert!(pluck.join("My Harp.json").is_file() && s.revision == revision && super::revision() > listed, "saving is no project edit");
        let all = run(&mut s, "preset.list", json!({"kind": "pluck"})).unwrap();
        assert_eq!(all.as_array().unwrap().last(), Some(&json!({"kind": "pluck", "name": "My Harp", "user": true})));
        assert_eq!(all[0]["user"], false);

        // Applied by name, whatever the case, over whatever the plugin was set to.
        s.execute("channel.param", &json!({"param": "decay", "value": 0.9})).unwrap();
        run(&mut s, "preset.apply", json!({"name": "my harp"})).unwrap();
        let decay = PluginKind::Pluck.param_index("decay").unwrap();
        assert_eq!(s.project.channels.last().unwrap().plugin.get(decay), 0.33);

        // Saving again replaces, and says so; an effect's goes by its slot.
        s.execute("channel.param", &json!({"param": "decay", "value": 0.5})).unwrap();
        // Where the spellings are distinct, a folder can block just the new one.
        let original = pluck.join("My Harp.json");
        let target = pluck.join("my harp.json");
        let before = std::fs::read(&original).unwrap();
        assert!(matches!(run(&mut s, "preset.save", json!({"name": "My Harp", "replace": false})), Err(Error::BadParam(_))));
        let raced = pluck.join("Unconfirmed.json");
        let result = save_with(&mut s, &json!({"name": "Unconfirmed", "replace": false}), |path, bytes, replace| {
            std::fs::write(path, &before)?;
            write_preset(path, bytes, replace)
        });
        assert!(matches!(result, Err(Error::Io(_))));
        assert_eq!(std::fs::read(&raced).unwrap(), before);
        std::fs::remove_file(raced).unwrap();
        changed();
        if !target.exists() {
            let found = previous(PluginKind::Pluck, "my harp").unwrap().unwrap();
            std::fs::write(&target, b"another preset").unwrap();
            assert!(matches!(retire_after_save(PluginKind::Pluck, "my harp", &found, &target), Err(Error::BadParam(_))));
            assert_eq!(std::fs::read(&original).unwrap(), before);
            assert_eq!(std::fs::read(&target).unwrap(), b"another preset");
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir(&target).unwrap();
            assert_eq!(previous(PluginKind::Pluck, "my harp").unwrap().as_deref(), Some("My Harp"));
            assert!(matches!(run(&mut s, "preset.save", json!({"name": "my harp"})), Err(Error::Io(_))));
            assert_eq!(std::fs::read(&original).unwrap(), before);
            std::fs::remove_dir(&target).unwrap();

            // A retry after a failed cleanup sees both files. Leave the choice of which to keep to the user.
            assert_eq!(of(PluginKind::Pluck), ["My Harp"]);
            let result = save_with(&mut s, &json!({"name": "my harp"}), |path, bytes, replace| {
                write_preset(path, bytes, replace)?;
                Err(std::io::Error::other("directory flush failed"))
            });
            assert!(matches!(result, Err(Error::Io(_))));
            let second = std::fs::read(&target).unwrap();
            assert_ne!(second, before);
            assert_eq!(of(PluginKind::Pluck).len(), 2);
            let mut chosen = Plugin::new(PluginKind::Pluck);
            load(&mut chosen, "My Harp", None).unwrap();
            assert_eq!(chosen.get(decay), 0.33);
            load(&mut chosen, "my harp", None).unwrap();
            assert_eq!(chosen.get(decay), 0.5);
            assert!(matches!(load(&mut chosen, "MY HARP", None), Err(Error::BadParam(_))));
            assert!(matches!(run(&mut s, "preset.delete", json!({"kind": "pluck", "name": "MY HARP"})), Err(Error::BadParam(_))));
            assert!(matches!(run(&mut s, "preset.rename", json!({"kind": "pluck", "from": "My Harp", "name": "my harp"})), Err(Error::BadParam(_))));
            assert!(matches!(run(&mut s, "preset.save", json!({"name": "my harp"})), Err(Error::BadParam(_))));
            assert_eq!(std::fs::read(&original).unwrap(), before);
            assert_eq!(std::fs::read(&target).unwrap(), second);
            std::fs::remove_file(&target).unwrap();
            let mut newer: Value = serde_json::from_slice(&before).unwrap();
            newer["params"]["decay"] = json!(0.7);
            let newer = serde_json::to_vec(&newer).unwrap();
            let result = save_with(&mut s, &json!({"name": "my harp"}), |path, bytes, replace| {
                write_preset(path, bytes, replace)?;
                craft_atomic::atomic_write(&original, &newer)
            });
            assert!(matches!(result, Err(Error::Io(reason)) if reason.contains("Both presets were kept")));
            assert_eq!(std::fs::read(&original).unwrap(), newer);
            assert_eq!(std::fs::read(&target).unwrap(), second);
            // Resolve it on disk while the browser still lists both, then retry without a refresh.
            assert_eq!(of(PluginKind::Pluck).len(), 2);
            std::fs::remove_file(&target).unwrap();
        }
        assert_eq!(run(&mut s, "preset.save", json!({"name": "my harp"})).unwrap()["replaced"], true);
        assert_eq!(of(PluginKind::Pluck), ["my harp"]);
        assert_ne!(std::fs::read(&target).unwrap(), before);
        #[cfg(unix)]
        {
            let referenced = folder().unwrap().join("preset-reference.txt");
            std::fs::write(&referenced, b"unchanged").unwrap();
            let linked = pluck.join("Linked.json");
            std::os::unix::fs::symlink(&referenced, &linked).unwrap();
            let lower = pluck.join("linked.json");
            let alias = lower.exists();
            assert!(run(&mut s, "preset.save", json!({"name": "linked"})).is_err());
            assert!(run(&mut s, "preset.save", json!({"name": "Linked"})).is_err());
            assert_eq!(std::fs::read(&referenced).unwrap(), b"unchanged");
            assert!(std::fs::symlink_metadata(&linked).unwrap().is_symlink());
            if !alias {
                assert!(std::fs::symlink_metadata(&lower).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
            }
            std::fs::remove_file(linked).unwrap();
            std::fs::remove_file(referenced).unwrap();
        }
        // Follow the filesystem for Unicode aliases outside our ASCII comparison.
        run(&mut s, "preset.save", json!({"name": "Écho"})).unwrap();
        let accented = pluck.join("Écho.json");
        let lower = pluck.join("écho.json");
        let before = std::fs::read(&accented).unwrap();
        let aliases = lower.exists();
        assert_eq!(would_replace(PluginKind::Pluck, "écho").unwrap(), aliases);
        s.execute("channel.param", &json!({"param": "decay", "value": 0.75})).unwrap();
        let unconfirmed = run(&mut s, "preset.save", json!({"name": "écho", "replace": false}));
        if aliases {
            assert!(matches!(unconfirmed, Err(Error::BadParam(_))));
            assert_eq!(std::fs::read(&accented).unwrap(), before);
            assert_eq!(run(&mut s, "preset.save", json!({"name": "écho", "replace": true})).unwrap()["replaced"], true);
            assert_eq!(std::fs::read(&accented).unwrap(), std::fs::read(&lower).unwrap());
        } else {
            assert_eq!(unconfirmed.unwrap()["replaced"], false);
            assert_eq!(std::fs::read(&accented).unwrap(), before);
        }
        assert_ne!(std::fs::read(&lower).unwrap(), before);
        // Leave the original fixture for the listing and rename checks below.
        std::fs::remove_file(lower).unwrap();
        if !aliases {
            std::fs::remove_file(accented).unwrap();
        }
        changed();

        s.execute("mixer.addEffect", &json!({"insert": 1, "kind": "tuner"})).unwrap();
        run(&mut s, "preset.save", json!({"insert": 1, "slot": 0, "name": "Baroque"})).unwrap();
        assert_eq!(find(PluginKind::Tuner, "baroque").as_deref(), Some("Baroque"));

        // A file from another version: out-of-range values are clamped, unknown parameters ignored,
        // missing ones left at their defaults.
        std::fs::write(pluck.join("Old.json"), br#"{"kind": "pluck", "params": {"decay": 99, "gone": 1, "damp": "x"}, "future": true}"#).unwrap();
        changed();
        let loaded = run(&mut s, "preset.apply", json!({"name": "Old"}));
        assert!(loaded.is_err(), "a value that is no number is no preset: {loaded:?}");
        std::fs::write(pluck.join("Old.json"), br#"{"kind": "pluck", "params": {"decay": 99, "gone": 1}, "future": true}"#).unwrap();
        run(&mut s, "preset.apply", json!({"name": "Old"})).unwrap();
        let plugin = &s.project.channels.last().unwrap().plugin;
        let d = &PluginKind::Pluck.params()[decay];
        assert_eq!((plugin.get(decay), plugin.params.len()), (d.max, PluginKind::Pluck.params().len()));
        for (name, text) in [("Torn", &b"{\"kind\": \"plu"[..]), ("Other", br#"{"kind": "tuner"}"#)] {
            std::fs::write(pluck.join(format!("{name}.json")), text).unwrap();
            changed();
            let before = s.project.clone();
            assert!(matches!(run(&mut s, "preset.apply", json!({"name": name})), Err(Error::Io(_))) && s.project == before, "{name}");
            run(&mut s, "preset.delete", json!({"kind": "pluck", "name": name})).unwrap();
        }

        // Renamed and deleted; names that are taken, are no file names or lead elsewhere are refused.
        run(&mut s, "preset.rename", json!({"kind": "pluck", "from": "OLD", "name": "Older"})).unwrap();
        assert_eq!(of(PluginKind::Pluck), ["my harp", "Older"]);
        assert!(run(&mut s, "preset.rename", json!({"kind": "pluck", "from": "Older", "name": "My Harp"})).is_err(), "taken");
        run(&mut s, "preset.rename", json!({"kind": "pluck", "from": "my harp", "name": "My Harp"})).unwrap();
        for bad in ["", "  ", "../escape", "a/b", "a\\b", "C:evil", ".hidden", "dot.", "nul", "COM1.x", "what?", &"x".repeat(MAX_NAME + 1), "Nylon"] {
            assert!(matches!(run(&mut s, "preset.save", json!({"name": bad})), Err(Error::BadParam(_))), "{bad:?} was taken for a name");
            assert!(run(&mut s, "preset.rename", json!({"kind": "pluck", "from": "Older", "name": bad})).is_err(), "{bad:?}");
            assert!(run(&mut s, "preset.delete", json!({"kind": "pluck", "name": bad})).is_err(), "{bad:?}");
        }
        assert!(!folder().unwrap().join("escape.json").exists() && !folder().unwrap().parent().unwrap().join("escape.json").exists());
        run(&mut s, "preset.delete", json!({"kind": "pluck", "name": "older"})).unwrap();
        run(&mut s, "preset.delete", json!({"kind": "tuner", "name": "Baroque"})).unwrap();
        assert_eq!((of(PluginKind::Pluck), of(PluginKind::Tuner)), (vec!["My Harp".to_string()], Vec::new()));
        for bad in [json!({"kind": "pluck", "name": "none"}), json!({"kind": "nope", "name": "My Harp"}), json!({"name": "My Harp"})] {
            assert!(run(&mut s, "preset.delete", bad.clone()).is_err(), "{bad}");
        }
        assert!(run(&mut s, "preset.save", json!({"name": "x", "channel": 99})).is_err() && run(&mut s, "preset.save", json!({})).is_err());

        // A sampler's preset brings its sample along; one without leaves the channel's own.
        s.execute("channel.add", &json!({"kind": "sampler", "sample": "kick.wav"})).unwrap();
        run(&mut s, "preset.save", json!({"name": "Kick"})).unwrap();
        s.execute("channel.sample", &json!({"path": "snare.wav"})).unwrap();
        run(&mut s, "preset.apply", json!({"name": "Kick"})).unwrap();
        assert_eq!(s.project.channels.last().unwrap().plugin.sample, "kick.wav");
        run(&mut s, "preset.delete", json!({"kind": "sampler", "name": "Kick"})).unwrap();
        run(&mut s, "preset.delete", json!({"kind": "pluck", "name": "My Harp"})).unwrap();

        // So does a kit's, pad by pad; a factory kit, which names no files, leaves the ones that are loaded.
        s.execute("channel.add", &json!({"kind": "drum-pads"})).unwrap();
        for (pad, path) in [(0, "kick.wav"), (4, "hat.wav")] {
            s.execute("pads.load", &json!({"pad": pad, "path": path})).unwrap();
        }
        s.execute("pads.set", &json!({"pad": 4, "tune": 3})).unwrap();
        run(&mut s, "preset.save", json!({"name": "My Kit"})).unwrap();
        s.execute("pads.load", &json!({"pad": 9, "path": "snare.wav"})).unwrap();
        s.execute("pads.clear", &json!({"pad": 4})).unwrap();
        let tune = 4 * loopcraft_project::drum_pads::STRIDE + loopcraft_project::drum_pads::TUNE;
        let kit = |s: &Session| (s.project.channels.last().unwrap().plugin.samples.clone(), s.project.channels.last().unwrap().plugin.get(tune));
        run(&mut s, "preset.apply", json!({"name": "Hats Choke"})).unwrap();
        assert_eq!(kit(&s).0.len(), 10, "{:?}", kit(&s));
        run(&mut s, "preset.apply", json!({"name": "my kit"})).unwrap();
        assert_eq!(kit(&s), (vec!["kick.wav".to_string(), String::new(), String::new(), String::new(), "hat.wav".into()], 3.0));
        run(&mut s, "preset.delete", json!({"kind": "drum-pads", "name": "My Kit"})).unwrap();
    }
}
