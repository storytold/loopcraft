//! The wallpaper theme: the palette a tool made from the wallpaper (matugen, pywal, wallust), as
//! a theme, read again when its file changes.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime};

use craft::theme::{Rgba, ThemeDef, Variants};
use loopcraft_engine::WallpaperSource;
use serde_json::{Value, json};

/// A palette file is a few kilobytes; anything much larger is not one.
const MAX_BYTES: u64 = 256 * 1024;

/// The files `source` may read, in the order a tie is settled. `data` is LoopCraft's data folder,
/// `cache` the user's cache folder, `wal` pywal's own where it was moved.
fn candidates(source: WallpaperSource, data: Option<&Path>, cache: Option<&Path>, wal: Option<&Path>) -> Vec<(WallpaperSource, PathBuf)> {
    use WallpaperSource::{Auto, Matugen, Pywal, Wallust};
    let all = [
        (Matugen, data.map(Path::to_path_buf)),
        (Pywal, wal.map(|dir| dir.join("colors.json")).or_else(|| cache.map(|dir| dir.join("wal/colors.json")))),
        (Wallust, cache.map(|dir| dir.join("wallust/colors.json"))),
    ];
    all.into_iter().filter(|(tool, _)| source == Auto || source == *tool).filter_map(|(tool, path)| path.map(|path| (tool, path))).collect()
}

fn here(source: WallpaperSource) -> Vec<(WallpaperSource, PathBuf)> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let cache = var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|home| home.join(".cache")));
    candidates(source, loopcraft_engine::autosave::matugen_theme_file().as_deref(), cache.as_deref(), var("PYWAL_CACHE_DIR").as_deref())
}

/// `#rrggbb`.
fn colour(value: &Value) -> Option<Rgba> {
    let hex = value.as_str()?.strip_prefix('#').filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    let [_, r, g, b] = n.to_be_bytes();
    Some(Rgba::rgb(r, g, b))
}

fn hex(Rgba([r, g, b, _]): Rgba) -> Value {
    json!(format!("#{r:02x}{g:02x}{b:02x}"))
}

fn luminance(Rgba([r, g, b, _]): Rgba) -> f32 {
    let linear = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `ink` moved towards `end` until it stands `ratio` out from every one of `on`.
fn readable(ink: Rgba, end: Rgba, on: &[Rgba], ratio: f32) -> Rgba {
    (0..=20).map(|step| super::mix(ink, end, step as f32 / 20.0)).find(|ink| on.iter().all(|face| contrast(*ink, *face) >= ratio)).unwrap_or(end)
}

/// A pywal palette (`special.background`, `special.foreground`, `colors.color0`…`color15`) as a
/// theme: LoopCraft's depth of surfaces stepped from the background towards the foreground, and
/// the most colourful of the six hues as the accent.
fn from_pywal(palette: &Value) -> Option<Vec<u8>> {
    let background = colour(&palette["special"]["background"])?;
    let foreground = colour(&palette["special"]["foreground"])?;
    // A mid grey background reads as whichever lettering stands out more on it.
    let dark = contrast(background, Rgba::WHITE) >= contrast(background, Rgba::BLACK);
    let (mode, base) = if dark { ("dark", super::CHARCOAL_FILE) } else { ("light", super::SAND_FILE) };
    // A mid background leaves too little room for lettering: push it away from the middle.
    let far = if dark { Rgba::BLACK } else { Rgba::WHITE };
    let near = if dark { Rgba::WHITE } else { Rgba::BLACK };
    let background = readable(background, far, &[near], 11.0);
    let step = |t: f32| super::mix(background, foreground, t);
    let shade = |t: f32| super::mix(background, Rgba::BLACK, t);
    let surfaces: [(&str, Rgba); 16] = if dark {
        [
            ("surface.background", step(0.0)),
            ("surface.canvas", step(0.01)),
            ("surface.panel", step(0.04)),
            ("surface.chrome", step(0.07)),
            ("surface.raised", step(0.08)),
            ("surface.title", step(0.08)),
            ("surface.lane", step(0.10)),
            ("surface.control", step(0.13)),
            ("surface.knob", step(0.15)),
            ("surface.sunken", shade(0.2)),
            ("line.border", shade(0.45)),
            ("line.divider", shade(0.15)),
            ("line.control_edge", shade(0.35)),
            ("line.button_edge", step(0.22)),
            ("overlay.grid", shade(0.5)),
            ("data.key_black", step(0.12)),
        ]
    } else {
        [
            ("surface.panel", step(0.0)),
            ("surface.canvas", super::mix(background, Rgba::WHITE, 0.5)),
            ("surface.raised", step(0.04)),
            ("surface.title", step(0.04)),
            ("surface.chrome", step(0.05)),
            ("surface.sunken", step(0.07)),
            ("surface.lane", step(0.08)),
            ("surface.control", step(0.09)),
            ("surface.background", step(0.12)),
            ("surface.knob", step(0.15)),
            ("line.border", step(0.24)),
            ("line.divider", step(0.2)),
            ("line.control_edge", step(0.24)),
            ("line.button_edge", step(0.24)),
            ("overlay.grid", step(0.22)),
            ("data.key_black", step(0.8)),
        ]
    };
    let face = |name: &str| surfaces.iter().find(|(token, _)| *token == name).map_or(background, |(_, c)| *c);
    let faces =
        ["surface.background", "surface.panel", "surface.chrome", "surface.raised", "surface.control", "surface.canvas", "surface.sunken", "surface.lane"]
            .map(face);
    let text = readable(foreground, near, &faces, 7.0);
    let muted = readable(super::mix(text, background, 0.3), text, &faces, 4.5);
    let spread = |Rgba([r, g, b, _]): Rgba| r.max(g).max(b) - r.min(g).min(b);
    let hue = (1..=6).filter_map(|n| colour(&palette["colors"][format!("color{n}")])).max_by_key(|c| spread(*c)).unwrap_or(text);
    let accent = readable(hue, text, &faces, 3.0);
    let on_accent = if contrast(Rgba::BLACK, accent) >= contrast(Rgba::WHITE, accent) { Rgba::BLACK } else { Rgba::WHITE };
    let playhead = readable(colour(&palette["colors"]["color3"]).unwrap_or(accent), text, &faces, 3.0);

    let mut theme: Value = serde_json::from_slice(base).ok()?;
    theme["id"] = json!("loopcraft.wallpaper");
    theme["name"] = json!("Match wallpaper");
    theme["seeds"]["accent"] = hex(accent);
    theme["seeds"]["neutral"] = hex(face("surface.panel"));
    let inks = [
        ("accent.indicator", accent),
        ("line.focus", super::mix(accent, text, 0.3)),
        ("text.on_accent_fill", on_accent),
        ("data.playhead", playhead),
        ("text.normal", text),
        ("text.muted", muted),
    ];
    let pins = theme[mode].as_object_mut()?;
    // The light file carries its own seeds beside its colours.
    if let Some(seeds) = pins.get_mut("seeds") {
        seeds["accent"] = hex(accent);
        seeds["neutral"] = hex(face("surface.panel"));
    }
    for (token, value) in surfaces.into_iter().chain(inks) {
        pins.insert(token.to_string(), hex(value));
    }
    if let Some(strong) = theme["high_contrast"][mode].as_object_mut() {
        for (token, value) in strong.iter_mut() {
            *value = hex(match token.as_str() {
                "text.normal" => near,
                "text.muted" => text,
                "accent.indicator" => readable(accent, near, &[background], 4.5),
                token if token.starts_with("surface.") => background,
                _ => readable(step(0.5), near, &[background], 4.5),
            });
        }
    }
    serde_json::to_vec(&theme).ok()
}

/// The theme in a palette file of `tool`, and whether it is dark.
fn parsed(tool: WallpaperSource, bytes: &[u8]) -> Option<(Arc<ThemeDef>, bool)> {
    // matugen's template writes a theme file; the others write their colours.
    let converted;
    let bytes = match tool {
        WallpaperSource::Matugen => bytes,
        _ => {
            converted = from_pywal(&serde_json::from_slice(bytes).ok()?)?;
            &converted
        }
    };
    let theme = craft::theme::format::parse(bytes).ok()?.theme;
    let dark = !matches!(theme.variants, Variants::LightOnly);
    Some((Arc::new(theme), dark))
}

/// The bytes of the file at `path`, no more than a palette can be.
fn read(path: &Path) -> Option<Vec<u8>> {
    // Asked of the path first: opening a pipe would wait for its writer.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

/// What is shown, and the file it came from.
#[derive(Default)]
struct Watched {
    looked: Option<Instant>,
    asked: Vec<(WallpaperSource, PathBuf)>,
    /// The file being worn and what it held: dates are no proof (a Nix store file has none).
    file: Option<(PathBuf, Vec<u8>)>,
    def: Option<(Arc<ThemeDef>, bool)>,
    /// The newest file that could not be read at the last look.
    broken: Option<PathBuf>,
    revision: u64,
}

impl Watched {
    /// Wears the newest of `candidates` that can be read. A file already worn that stops parsing
    /// (half written, say) keeps the colours shown from it, another one that does not parse is
    /// passed over, and either is tried again at the next look. No usable file drops the colours.
    fn look(&mut self, candidates: Vec<(WallpaperSource, PathBuf)>) {
        let mut found: Vec<(SystemTime, WallpaperSource, PathBuf)> = candidates
            .iter()
            .filter_map(|(tool, path)| {
                let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
                Some((meta.modified().ok()?, *tool, path.clone()))
            })
            .collect();
        // Stable: of two written at once, the first asked for wins.
        found.sort_by_key(|(time, ..)| std::cmp::Reverse(*time));
        self.asked = candidates;
        self.broken = None;
        for (_, tool, path) in found {
            let bytes = read(&path);
            if bytes.is_some() && self.file.as_ref().is_some_and(|(worn, held)| *worn == path && Some(held) == bytes.as_ref()) {
                return;
            }
            if let Some((def, bytes)) = bytes.and_then(|bytes| Some((parsed(tool, &bytes)?, bytes))) {
                self.def = Some(def);
                self.file = Some((path, bytes));
                self.revision = self.revision.wrapping_add(1);
                return;
            }
            self.broken.get_or_insert_with(|| path.clone());
            if self.file.as_ref().is_some_and(|(worn, _)| *worn == path) {
                return;
            }
        }
        self.file = None;
        if self.def.take().is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    fn status(&self) -> String {
        match (&self.file, &self.broken) {
            (Some((worn, _)), Some(broken)) if worn == broken => {
                format!("Cannot read {}: keeping the colors last read from it", broken.display())
            }
            (Some((worn, _)), Some(broken)) => format!("Cannot read {}. Colors from {}", broken.display(), worn.display()),
            (Some((worn, _)), None) => format!("Colors from {}", worn.display()),
            (None, Some(broken)) => format!("Cannot read {}", broken.display()),
            (None, None) if self.asked.is_empty() => "No palette files can be read here".to_string(),
            (None, None) => {
                let wanted: Vec<String> = self.asked.iter().map(|(_, path)| path.display().to_string()).collect();
                format!("No palette found. Looked for {}", wanted.join(", "))
            }
        }
    }
}

static WATCHED: Mutex<Option<Watched>> = Mutex::new(None);

fn watched<R>(source: WallpaperSource, read: impl FnOnce(&Watched) -> R) -> R {
    // The web has no files to watch, and no `Instant` either.
    if cfg!(target_arch = "wasm32") {
        return read(&Watched::default());
    }
    let mut held = WATCHED.lock().unwrap_or_else(PoisonError::into_inner);
    let watched = held.get_or_insert_with(Watched::default);
    let wanted = here(source);
    if wanted != watched.asked || watched.looked.is_none_or(|at| at.elapsed() >= super::WALLPAPER_POLL) {
        watched.looked = Some(Instant::now());
        watched.look(wanted);
    }
    read(watched)
}

pub(crate) fn current(source: WallpaperSource) -> Option<(Arc<ThemeDef>, bool)> {
    watched(source, |w| w.def.clone())
}

pub(crate) fn revision(source: WallpaperSource) -> u64 {
    watched(source, |w| w.revision)
}

/// Where the colours come from, for the settings page.
pub(crate) fn status(source: WallpaperSource) -> String {
    watched(source, Watched::status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pywal(background: &str, foreground: &str, accent: &str) -> Vec<u8> {
        let colors: serde_json::Map<String, Value> = (0..16).map(|n| (format!("color{n}"), json!(if n == 4 { accent } else { background }))).collect();
        serde_json::to_vec(&json!({"special": {"background": background, "foreground": foreground, "cursor": foreground}, "colors": colors})).unwrap()
    }

    #[test]
    fn a_pywal_palette_of_any_tone_gives_lettering_that_can_be_read() {
        // Dark, light, lettering nearly the background's colour, and a mid grey.
        for (background, foreground, accent) in
            [("#101418", "#d8dee9", "#5e81ac"), ("#fdf6e3", "#586e75", "#268bd2"), ("#202020", "#2a2a2a", "#222222"), ("#808080", "#909090", "#787878")]
        {
            let (def, _) = parsed(WallpaperSource::Pywal, &pywal(background, foreground, accent)).unwrap();
            let report = craft::theme::report::contrast_report(&def);
            for appearance in &report {
                assert!(appearance.warnings.is_empty(), "{background} {foreground}, {}: {:?}", appearance.label(), appearance.warnings);
            }
        }
        assert!(parsed(WallpaperSource::Pywal, b"{\"special\":{\"background\":\"#zzzzzz\"}}").is_none());
    }

    #[test]
    fn auto_wears_the_newest_file_reads_it_again_and_keeps_it_through_a_half_write() {
        let dir = crate::rig::sandbox("wallpaper");
        let (data, cache) = (dir.join("matugen-theme.json"), dir.join("cache"));
        std::fs::create_dir_all(cache.join("wal")).unwrap();
        let files = || candidates(WallpaperSource::Auto, Some(&data), Some(&cache), None);
        let mut watched = Watched::default();
        watched.look(files());
        assert!(watched.def.is_none() && watched.status().starts_with("No palette found"));
        let at = |path: &Path, bytes: &[u8], seconds: u64| {
            std::fs::write(path, bytes).unwrap();
            std::fs::File::options().write(true).open(path).unwrap().set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)).unwrap();
        };
        at(&data, super::super::CHARCOAL_FILE, 1000);
        watched.look(files());
        assert!(watched.def.as_ref().unwrap().1, "matugen's theme file");
        at(&cache.join("wal/colors.json"), &pywal("#fdf6e3", "#586e75", "#268bd2"), 2000);
        watched.look(files());
        let (light, dark) = watched.def.clone().unwrap();
        assert!(!dark, "pywal wrote later");
        at(&cache.join("wal/colors.json"), b"{ half a fi", 3000);
        watched.look(files());
        assert!(Arc::ptr_eq(&watched.def.as_ref().unwrap().0, &light), "a broken file keeps what was shown");
        watched.look(candidates(WallpaperSource::Matugen, Some(&data), Some(&cache), None));
        assert!(watched.def.as_ref().unwrap().1, "the source picked, though older");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_reported_passed_over_and_tried_again() {
        let dir = crate::rig::sandbox("wallpaper-broken");
        let (data, cache) = (dir.join("matugen-theme.json"), dir.join("cache"));
        std::fs::create_dir_all(cache.join("wal")).unwrap();
        let wal = cache.join("wal/colors.json");
        let at = |path: &Path, bytes: &[u8], seconds: u64| {
            std::fs::write(path, bytes).unwrap();
            std::fs::File::options().write(true).open(path).unwrap().set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)).unwrap();
        };
        let files = || candidates(WallpaperSource::Auto, Some(&data), Some(&cache), None);
        let good = pywal("#101418", "#d8dee9", "#5e81ac");
        let broken = vec![b' '; good.len()];
        at(&data, super::super::CHARCOAL_FILE, 1000);
        at(&wal, &broken, 2000);
        let mut watched = Watched::default();
        watched.look(files());
        assert!(watched.def.is_some(), "the older provider is worn");
        assert!(watched.status().starts_with("Cannot read") && watched.status().contains("Colors from"));
        // Same time and size, now whole: read again all the same.
        at(&wal, &good, 2000);
        watched.look(files());
        assert!(watched.status().starts_with("Colors from") && watched.status().contains("wal"));
        let worn = watched.revision;
        at(&wal, &vec![b' '; MAX_BYTES as usize + 1], 3000);
        watched.look(files());
        assert!(watched.status().contains("keeping the colors"));
        assert_eq!(watched.revision, worn, "nothing changed on screen");
        // Other colours in a file of the same date and length (as in a Nix store).
        at(&wal, &pywal("#181410", "#d8dee9", "#5e81ac"), 2000);
        watched.look(files());
        assert_eq!(watched.revision, worn + 1);
    }
}
