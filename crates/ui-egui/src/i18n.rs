//! Interface localization and right-to-left (RTL) display support backed by [`craft_i18n`].
//!
//! Lookup helpers (`tl!`, [`t`], [`fmt`], [`trn`]) always return logical strings so AccessKit
//! labels, command search, and placeholder substitution operate on logical text without
//! double-reordering. [`display`] performs UAX #9 visual reordering for `egui` 0.36 only at the
//! rendering boundary.

use std::borrow::Cow;
use std::cell::Cell;
use std::sync::LazyLock;

use craft_i18n::{Direction, I18n, Lang};
use unicode_bidi::BidiInfo;
use unicode_segmentation::UnicodeSegmentation;

pub const SYSTEM: &str = "auto";

/// Embedded catalogs (`(code, shared, app)`).
pub static CRAFT_I18N: &craft_i18n::Embedded = &[("he", "", include_str!("i18n/he.tsv"))];

const RTL_CODES: &[&str] = &["ar", "arc", "ckb", "dv", "fa", "he", "iw", "ji", "nqo", "ps", "sd", "syr", "ug", "ur", "yi"];

const RTL_SCRIPTS: &[&str] = &["adlm", "arab", "hebr", "nkoo", "syrc", "thaa"];

pub static I18N: LazyLock<I18n> = LazyLock::new(|| {
    // Web builds omit `CRAFT_FONTS` for size budget and cannot probe OS font files, so only offer
    // Hebrew when a Hebrew face is available (native builds or an embedded Hebrew font).
    let offered: &[&str] = if cfg!(target_arch = "wasm32") && !crate::theme::has_embedded_hebrew_font() { &[] } else { &["he"] };
    let (i18n, problems) = I18n::new(CRAFT_I18N, offered);
    for problem in problems {
        eprintln!("translation catalog: {problem}");
    }
    i18n
});

thread_local! {
    static CURRENT: Cell<Lang> = const { Cell::new(Lang::EN) };
}

/// Look up a UI string in the active thread's interface language (logical order).
#[macro_export]
macro_rules! tl {
    ($s:expr) => {
        $crate::i18n::t($s)
    };
}
pub use tl;

/// Draw the interface in `lang` on the current thread.
pub fn set_current(lang: Lang) {
    CURRENT.set(lang);
}

/// The active thread's interface language.
pub fn current() -> Lang {
    CURRENT.get()
}

/// The Hebrew locale when embedded and offered.
pub fn hebrew() -> Option<Lang> {
    I18N.from_code("he")
}

/// Canonical BCP 47 code for `lang`.
pub fn code(lang: Lang) -> &'static str {
    I18N.code(lang)
}

/// Offered `(Lang, code, native_name)` entries, English first.
pub fn languages() -> Vec<(Lang, &'static str, &'static str)> {
    I18N.languages().iter().copied().map(|lang| (lang, I18N.code(lang), I18N.name(lang))).collect()
}

/// Maps retired ISO 639-1 language subtags (`iw` -> `he`, `ji` -> `yi`, `in` -> `id`) while
/// preserving script, region, encoding, and modifier suffixes.
pub fn normalize_legacy_tag(tag: &str) -> Cow<'_, str> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return Cow::Borrowed("");
    }
    let sep = trimmed.find(['-', '_', '.', '@']);
    let (primary, rest) = match sep {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };
    let mapped = match primary.to_ascii_lowercase().as_str() {
        "iw" => Some("he"),
        "ji" => Some("yi"),
        "in" => Some("id"),
        _ => None,
    };
    match mapped {
        Some(canonical) => Cow::Owned(format!("{canonical}{rest}")),
        None => Cow::Borrowed(trimmed),
    }
}

/// Returns true when `tag` denotes a right-to-left language or RTL RFC 5646 script subtag,
/// rejecting `x-*` private-use and `i-*` irregular tags.
pub fn is_rtl_code(tag: &str) -> bool {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stripped = trimmed.split(['.', '@']).next().unwrap_or("");
    let normalized = normalize_legacy_tag(stripped);
    let parts: Vec<String> = normalized.split(['-', '_']).filter(|part| !part.is_empty()).map(|part| part.to_ascii_lowercase()).collect();
    let Some(primary) = parts.first().map(String::as_str) else {
        return false;
    };
    if matches!(primary, "x" | "i") {
        return false;
    }
    if RTL_CODES.contains(&primary) {
        return true;
    }
    // RFC 5646 script subtag sits directly after the primary language subtag (or extlang subtags)
    // as a 4-letter alphabetic subtag, before any region/variant/private-use subtag.
    if let Some(script) = parts.get(1..).and_then(|rest| {
        rest.iter()
            .take_while(|sub| !matches!(sub.as_str(), "x" | "t" | "u") && sub.len() != 1)
            .find(|sub| sub.len() == 4 && sub.bytes().all(|b| b.is_ascii_alphabetic()))
    }) && RTL_SCRIPTS.contains(&script.as_str())
    {
        return true;
    }
    craft_i18n::direction(normalized.as_ref()) == Direction::Rtl
}

/// Whether `lang` uses a right-to-left interface layout.
pub fn is_rtl_lang(lang: Lang) -> bool {
    I18N.rtl(lang) || is_rtl_code(code(lang))
}

/// Whether the active interface language uses a right-to-left layout.
pub fn is_rtl() -> bool {
    is_rtl_lang(current())
}

fn match_tag_with_legacy(raw: &str) -> Option<Lang> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    I18N.match_tag(trimmed).or_else(|| {
        let normalized = normalize_legacy_tag(trimmed);
        (!normalized.is_empty()).then(|| I18N.match_tag(normalized.as_ref())).flatten()
    })
}

fn resolve_system_with(env: &impl Fn(&str) -> Option<String>) -> Lang {
    #[cfg(any(test, all(unix, not(any(target_vendor = "apple", target_os = "android")))))]
    {
        if let Some(val) = env("LANGUAGE")
            && let Some(lang) = val.split(':').find_map(match_tag_with_legacy)
        {
            return lang;
        }
        for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Some(val) = env(key)
                && let Some(lang) = match_tag_with_legacy(&val)
            {
                return lang;
            }
        }
    }
    #[cfg(not(any(test, all(unix, not(any(target_vendor = "apple", target_os = "android"))))))]
    let _ = env;
    I18N.system_lang()
}

/// Resolves a preference (`auto`, `en`, `he`, `iw`, or BCP 47 tag) with a custom env probe.
pub fn resolve_with(pref: &str, env: &impl Fn(&str) -> Option<String>) -> Lang {
    let trimmed = pref.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(SYSTEM) {
        return resolve_system_with(env);
    }
    let normalized = normalize_legacy_tag(trimmed);
    I18N.from_code(normalized.as_ref()).or_else(|| match_tag_with_legacy(trimmed)).unwrap_or_else(|| resolve_system_with(env))
}

/// Resolves a preference (`auto`, `en`, `he`, `iw`, or BCP 47 tag) to an offered [`Lang`].
pub fn resolve(pref: &str) -> Lang {
    resolve_with(pref, &|key| std::env::var(key).ok())
}

/// Translates `key` in the active language (logical text order).
pub fn t(key: &str) -> &str {
    I18N.t(current(), key)
}

/// Translates `key` in `lang` (logical text order).
pub fn tr(lang: Lang, key: &str) -> &str {
    I18N.t(lang, key)
}

/// Translates `n` with CLDR plural rules in the active language (logical text order).
pub fn trn(n: u64, one: &str, other: &str) -> String {
    I18N.trn_plain(current(), n, one, other)
}

fn strip_bidi_controls(text: &str) -> Cow<'_, str> {
    if !text.chars().any(is_bidi_control) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.chars().filter(|c| !is_bidi_control(*c)).collect())
}

/// Formats `template_key` with named `{placeholder}` values in the active language (logical order).
pub fn fmt(template_key: &str, args: &[(&str, &str)]) -> String {
    let template = t(template_key);
    let cleaned: Vec<(&str, Cow<'_, str>)> = args.iter().map(|&(k, v)| (k, strip_bidi_controls(v))).collect();
    let borrowed: Vec<(&str, &str)> = cleaned.iter().map(|(k, v)| (*k, v.as_ref())).collect();
    craft_i18n::fmt(template, &borrowed)
}

const fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

const fn is_rtl_char(c: char) -> bool {
    matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FEFF}')
}

const fn is_hebrew_script(c: char) -> bool {
    matches!(c, '\u{0590}'..='\u{05FF}' | '\u{FB1D}'..='\u{FB4F}')
}

const fn mirror_bracket(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        _ => c,
    }
}

/// Protects leading `-`/`+` before numbers and leading `.` before file extensions as LTR spans
/// so UAX #9 keeps `-700`, `+35`, and `.loopproj` intact inside RTL lines.
fn isolate_ltr_tokens(line: &str) -> Cow<'_, str> {
    let bytes = line.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut last = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        let prev = bytes.get(i.wrapping_sub(1)).copied();
        let at_boundary = i == 0 || matches!(prev, Some(b' ' | b'\t' | b'(' | b'[' | b'{' | b'"' | b'\'' | b':' | b'/'));
        let at_signed_num_boundary = at_boundary || (ch == b'+' && prev == Some(b'-'));
        if at_signed_num_boundary && matches!(ch, b'-' | b'+') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            let mut end = i + 1;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                end += 1;
            }
            out.push_str(&line[last..i]);
            out.push('\u{2066}');
            out.push_str(&line[i..end]);
            out.push('\u{2069}');
            last = end;
            i = end;
            continue;
        }
        if at_boundary && ch == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_alphanumeric) {
            let mut end = i + 1;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            out.push_str(&line[last..i]);
            out.push('\u{2066}');
            out.push_str(&line[i..end]);
            out.push('\u{2069}');
            last = end;
            i = end;
            continue;
        }
        i += 1;
    }
    if last == 0 {
        return Cow::Borrowed(line);
    }
    out.push_str(&line[last..]);
    Cow::Owned(out)
}

fn visual_rtl_line(line: &str) -> String {
    if line.is_empty() {
        return String::new();
    }
    let prepared = isolate_ltr_tokens(line);
    let bidi = BidiInfo::new(prepared.as_ref(), None);
    let Some(para) = bidi.paragraphs.first() else {
        return strip_bidi_controls(line).into_owned();
    };
    let (levels, runs) = bidi.visual_runs(para, para.range.clone());
    let mut out = String::with_capacity(line.len());
    for run in runs {
        let rtl_run = levels.get(run.start).is_some_and(|level| level.is_rtl());
        if let Some(slice) = prepared.get(run) {
            if rtl_run {
                // `epaint 0.36.2` splits runs by font face (spaces/ASCII punctuation use the Latin
                // UI face while Hebrew letters fall back to the Hebrew face) and shapes each run
                // with `harfrust::UnicodeBuffer::guess_segment_properties()`, which reverses Hebrew
                // runs into visual order. Reverse token order across the RTL run, while keeping each
                // contiguous Hebrew-script span in logical order so HarfRust shapes and reverses it
                // exactly once.
                let mut tokens: Vec<(bool, usize, usize)> = Vec::new();
                let mut pos = 0;
                while pos < slice.len() {
                    let rest = &slice[pos..];
                    let Some(first) = rest.chars().next() else {
                        break;
                    };
                    if is_hebrew_script(first) {
                        let mut end = pos + first.len_utf8();
                        while end < slice.len() {
                            let Some(ch) = slice[end..].chars().next() else {
                                break;
                            };
                            if !is_hebrew_script(ch) {
                                break;
                            }
                            end += ch.len_utf8();
                        }
                        tokens.push((true, pos, end));
                        pos = end;
                    } else {
                        let grapheme = rest.graphemes(true).next().unwrap_or(rest);
                        let end = pos + grapheme.len();
                        tokens.push((false, pos, end));
                        pos = end;
                    }
                }
                for (is_heb, start, end) in tokens.into_iter().rev() {
                    let tok = &slice[start..end];
                    if is_heb {
                        for ch in tok.chars() {
                            if !is_bidi_control(ch) {
                                out.push(ch);
                            }
                        }
                    } else {
                        let mut chars = tok.chars().filter(|ch| !is_bidi_control(*ch)).peekable();
                        if let Some(first) = chars.next() {
                            if chars.peek().is_none() {
                                out.push(mirror_bracket(first));
                            } else {
                                out.push(first);
                                out.extend(chars);
                            }
                        }
                    }
                }
            } else {
                for ch in slice.chars() {
                    if !is_bidi_control(ch) {
                        out.push(ch);
                    }
                }
            }
        }
    }
    out
}

/// Converts logical text into visual left-to-right painting order for `egui` 0.36 RTL rendering,
/// preserving newline boundaries and stripping invisible BiDi control characters.
pub fn visual_rtl(logical: &str) -> String {
    if !logical.contains('\n') {
        return visual_rtl_line(logical);
    }
    logical.split('\n').map(visual_rtl_line).collect::<Vec<_>>().join("\n")
}

/// Converts a logical string for `egui` 0.36 display when the active language is RTL and the text
/// contains RTL characters or BiDi isolates; otherwise strips stray BiDi marks and borrows as-is.
pub fn display(logical: &str) -> Cow<'_, str> {
    if !is_rtl() {
        return strip_bidi_controls(logical);
    }
    if !logical.chars().any(|c| is_rtl_char(c) || is_bidi_control(c)) {
        return Cow::Borrowed(logical);
    }
    Cow::Owned(visual_rtl(logical))
}

/// Draws an `egui` label with visual RTL reordering when active.
pub fn label(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.label(display(text).as_ref())
}

/// Draws an `egui` button with visual RTL text and a logical AccessKit label.
pub fn button(ui: &mut egui::Ui, logical_label: &str) -> egui::Response {
    enabled_button(ui, true, logical_label)
}

/// Draws a padded `egui` button (`  label  `) with visual RTL text and an unpadded logical AccessKit label.
pub fn padded_button(ui: &mut egui::Ui, logical_label: &str) -> egui::Response {
    let shown = format!("  {}  ", display(logical_label));
    let resp = ui.add(egui::Button::new(shown));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, logical_label));
    resp
}

/// Draws an `egui` button enabled when `enabled`, with visual RTL text and a logical AccessKit label.
pub fn enabled_button(ui: &mut egui::Ui, enabled: bool, logical_label: &str) -> egui::Response {
    let shown = display(logical_label);
    let resp = ui.add_enabled(enabled, egui::Button::new(shown.as_ref()));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, logical_label));
    resp
}

/// Configuration for [`singleline_edit`], handling logical Hebrew/RTL cursor mapping and editing.
pub struct SingleLineEdit<'a> {
    pub id: Option<egui::Id>,
    pub desired_width: f32,
    pub font: Option<egui::FontId>,
    pub text_color: Option<egui::Color32>,
    pub hint_text: &'a str,
    pub frame: bool,
    pub margin: egui::Vec2,
    pub horizontal_align: egui::Align,
    pub char_limit: usize,
    pub lock_focus: bool,
    pub select_all: bool,
    pub focus_now: bool,
}

impl<'a> Default for SingleLineEdit<'a> {
    fn default() -> Self {
        Self {
            id: None,
            desired_width: 200.0,
            font: None,
            text_color: None,
            hint_text: "",
            frame: true,
            margin: egui::vec2(4.0, 2.0),
            horizontal_align: egui::Align::Min,
            char_limit: usize::MAX,
            lock_focus: false,
            select_all: false,
            focus_now: false,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct RtlEditState {
    cursor: usize,
    anchor: usize,
    scroll_x: f32,
}

struct VisualCluster {
    char_start: usize,
    char_end: usize,
    rtl: bool,
    min_x: f32,
    max_x: f32,
}

fn build_visual_clusters(
    text: &str,
    rtl_base: bool,
    font_id: egui::FontId,
    color: egui::Color32,
    ui: &egui::Ui,
) -> (Vec<VisualCluster>, std::sync::Arc<egui::Galley>) {
    let base = rtl_base.then_some(unicode_bidi::Level::rtl());
    let bidi = BidiInfo::new(text, base);
    let mut byte_to_char = vec![0usize; text.len() + 1];
    let mut ci = 0usize;
    for (bi, ch) in text.char_indices() {
        byte_to_char[bi] = ci;
        ci += 1;
        let end = bi + ch.len_utf8();
        for slot in &mut byte_to_char[bi + 1..=end] {
            *slot = ci;
        }
    }
    let mut clusters: Vec<VisualCluster> = Vec::new();
    let mut job = egui::text::LayoutJob::default();
    let format = egui::TextFormat { font_id, color, ..Default::default() };
    if let Some(para) = bidi.paragraphs.first() {
        let (levels, runs) = bidi.visual_runs(para, para.range.clone());
        for run in runs {
            let rtl_run = levels.get(run.start).is_some_and(|l| l.is_rtl());
            let Some(slice) = text.get(run.clone()) else {
                continue;
            };
            let mut local: Vec<(usize, usize, &str)> = slice.grapheme_indices(true).map(|(off, g)| (run.start + off, run.start + off + g.len(), g)).collect();
            if rtl_run {
                local.reverse();
            }
            for (bs, be, g) in local {
                let cs = byte_to_char.get(bs).copied().unwrap_or(0);
                let ce = byte_to_char.get(be).copied().unwrap_or(cs);
                let mut shown = String::with_capacity(g.len());
                if rtl_run {
                    let mut chs = g.chars().peekable();
                    if let Some(first) = chs.next() {
                        if chs.peek().is_none() {
                            shown.push(mirror_bracket(first));
                        } else {
                            shown.push(first);
                            shown.extend(chs);
                        }
                    }
                } else {
                    shown.push_str(g);
                }
                // One grapheme per section prevents `epaint`/`harfrust` from reversing glyphs out of
                // alignment with `clusters[v]` while preserving combining marks on their base letter.
                job.append(&shown, 0.0, format.clone());
                clusters.push(VisualCluster { char_start: cs, char_end: ce, rtl: rtl_run, min_x: 0.0, max_x: 0.0 });
            }
        }
    }
    let galley = ui.painter().layout_job(job);
    if let Some(row) = galley.rows.first() {
        let mut glyph_idx = 0usize;
        for c in &mut clusters {
            let n_chars = c.char_end.saturating_sub(c.char_start);
            let slice = row.glyphs.get(glyph_idx..glyph_idx + n_chars).unwrap_or(&[]);
            if let Some(first) = slice.first() {
                c.min_x = first.pos.x;
                c.max_x = first.pos.x + slice.iter().map(|g| g.advance_width).sum::<f32>();
            }
            glyph_idx += n_chars;
        }
    }
    (clusters, galley)
}

fn char_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices().nth(char_idx).map_or(text.len(), |(b, _)| b)
}

fn prev_grapheme_char(text: &str, cursor_char: usize) -> usize {
    let cursor_byte = char_to_byte(text, cursor_char);
    let mut prev_b = 0usize;
    for (bi, _) in text[..cursor_byte].grapheme_indices(true) {
        prev_b = bi;
    }
    text[..prev_b].chars().count()
}

fn next_grapheme_char(text: &str, cursor_char: usize) -> usize {
    let cursor_byte = char_to_byte(text, cursor_char);
    let Some(next) = text[cursor_byte..].graphemes(true).next() else {
        return cursor_char;
    };
    text[..cursor_byte + next.len()].chars().count()
}

fn cursor_from_visual_x(clusters: &[VisualCluster], rel_x: f32) -> usize {
    let Some(first) = clusters.first() else {
        return 0;
    };
    if rel_x <= first.min_x {
        return if first.rtl { first.char_end } else { first.char_start };
    }
    for c in clusters {
        if rel_x <= c.max_x {
            let mid = (c.min_x + c.max_x) * 0.5;
            return if c.rtl {
                if rel_x >= mid { c.char_start } else { c.char_end }
            } else if rel_x < mid {
                c.char_start
            } else {
                c.char_end
            };
        }
    }
    let Some(last) = clusters.last() else {
        return 0;
    };
    if last.rtl { last.char_start } else { last.char_end }
}

fn visual_x_for_cursor(clusters: &[VisualCluster], cursor: usize, total_chars: usize) -> f32 {
    if clusters.is_empty() {
        return 0.0;
    }
    if cursor == 0 {
        for c in clusters {
            if c.char_start == 0 {
                return if c.rtl { c.max_x } else { c.min_x };
            }
        }
    }
    if cursor == total_chars {
        for c in clusters {
            if c.char_end == total_chars {
                return if c.rtl { c.min_x } else { c.max_x };
            }
        }
    }
    for c in clusters {
        if c.char_end == cursor {
            return if c.rtl { c.min_x } else { c.max_x };
        }
        if c.char_start == cursor {
            return if c.rtl { c.max_x } else { c.min_x };
        }
    }
    clusters.last().map_or(0.0, |c| c.max_x)
}

/// Single-line text editor that delegates to `egui::TextEdit` for pure LTR text and provides
/// logical-to-visual RTL cursor/pointer mapping when `text` contains RTL characters.
pub fn singleline_edit(ui: &mut egui::Ui, text: &mut String, opts: SingleLineEdit<'_>) -> egui::Response {
    let id = opts.id.unwrap_or_else(|| ui.next_auto_id());
    if !text.chars().any(is_rtl_char) {
        let mut edit = egui::TextEdit::singleline(text)
            .id(id)
            .desired_width(opts.desired_width)
            .margin(opts.margin)
            .align(egui::Align2([opts.horizontal_align, egui::Align::TOP]))
            .char_limit(opts.char_limit)
            .lock_focus(opts.lock_focus);
        if !opts.frame {
            edit = edit.frame(egui::Frame::NONE);
        }
        if let Some(font) = opts.font {
            edit = edit.font(font);
        }
        if let Some(color) = opts.text_color {
            edit = edit.text_color(color);
        }
        if !opts.hint_text.is_empty() {
            edit = edit.hint_text(display(opts.hint_text).into_owned());
        }
        let mut shown = edit.show(ui);
        if opts.focus_now {
            shown.response.request_focus();
        }
        if opts.select_all {
            let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()));
            shown.state.cursor.set_char_range(Some(all));
            shown.state.store(ui.ctx(), shown.response.id);
        }
        return shown.response.response;
    }

    let font_id = opts.font.unwrap_or_else(|| egui::TextStyle::Body.resolve(ui.style()));
    let color = opts.text_color.unwrap_or_else(|| ui.visuals().text_color());
    let row_height = ui.fonts_mut(|f| f.row_height(&font_id));
    let margin = if opts.frame { opts.margin } else { egui::Vec2::ZERO };
    let min_size = egui::vec2(opts.desired_width, row_height + margin.y * 2.0);
    let (rect, mut resp) = ui.allocate_at_least(min_size, egui::Sense::click_and_drag());
    if opts.focus_now {
        resp.request_focus();
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        ui.output_mut(|o| o.mutable_text_under_cursor = true);
    }

    let total_chars = text.chars().count();
    let mut state = ui.ctx().data_mut(|d| d.get_temp::<RtlEditState>(id)).unwrap_or(RtlEditState { cursor: total_chars, anchor: total_chars, scroll_x: 0.0 });
    state.cursor = state.cursor.min(total_chars);
    state.anchor = state.anchor.min(total_chars);
    if opts.select_all {
        state.anchor = 0;
        state.cursor = total_chars;
    }

    let inner_rect = rect.shrink2(margin);
    let (clusters, galley) = build_visual_clusters(text, is_rtl(), font_id.clone(), color, ui);
    let galley_w = galley.size().x;
    let align_offset_x = match opts.horizontal_align {
        egui::Align::Max => (inner_rect.width() - galley_w).max(0.0),
        egui::Align::Center => ((inner_rect.width() - galley_w) * 0.5).max(0.0),
        egui::Align::Min => 0.0,
    };

    if let Some(pointer_pos) = resp.interact_pointer_pos() {
        let rel_x = pointer_pos.x - (inner_rect.left() + align_offset_x - state.scroll_x);
        let hit_cursor = cursor_from_visual_x(&clusters, rel_x);
        if resp.clicked() || ui.input(|i| i.pointer.primary_pressed()) {
            state.cursor = hit_cursor;
            if !ui.input(|i| i.modifiers.shift) {
                state.anchor = hit_cursor;
            }
            resp.request_focus();
        } else if ui.is_being_dragged(resp.id) {
            state.cursor = hit_cursor;
        }
    }

    let mut changed = false;
    if resp.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
        let events = ui.input(|i| i.events.clone());
        let rtl_dir = is_rtl();
        for ev in events {
            match ev {
                egui::Event::Text(s) | egui::Event::Paste(s) => {
                    let s = s.replace(['\r', '\n'], "");
                    if !s.is_empty() {
                        let (lo, hi) = (state.anchor.min(state.cursor), state.anchor.max(state.cursor));
                        let lo_b = char_to_byte(text, lo);
                        let hi_b = char_to_byte(text, hi);
                        let remaining = opts.char_limit.saturating_sub(text.chars().count().saturating_sub(hi - lo));
                        let clipped: String = s.chars().take(remaining).collect();
                        let added_chars = clipped.chars().count();
                        text.replace_range(lo_b..hi_b, &clipped);
                        state.cursor = lo + added_chars;
                        state.anchor = state.cursor;
                        changed = true;
                    }
                }
                egui::Event::Copy => {
                    let (lo, hi) = (state.anchor.min(state.cursor), state.anchor.max(state.cursor));
                    if lo < hi {
                        ui.ctx().copy_text(text[char_to_byte(text, lo)..char_to_byte(text, hi)].to_string());
                    }
                }
                egui::Event::Cut => {
                    let (lo, hi) = (state.anchor.min(state.cursor), state.anchor.max(state.cursor));
                    if lo < hi {
                        let lo_b = char_to_byte(text, lo);
                        let hi_b = char_to_byte(text, hi);
                        ui.ctx().copy_text(text[lo_b..hi_b].to_string());
                        text.replace_range(lo_b..hi_b, "");
                        state.cursor = lo;
                        state.anchor = lo;
                        changed = true;
                    }
                }
                egui::Event::Key { key, pressed: true, modifiers, .. } => match key {
                    egui::Key::A if modifiers.command => {
                        state.anchor = 0;
                        state.cursor = text.chars().count();
                    }
                    egui::Key::Backspace => {
                        let (lo, hi) = (state.anchor.min(state.cursor), state.anchor.max(state.cursor));
                        if lo < hi {
                            text.replace_range(char_to_byte(text, lo)..char_to_byte(text, hi), "");
                            state.cursor = lo;
                            state.anchor = lo;
                            changed = true;
                        } else if state.cursor > 0 {
                            let prev = prev_grapheme_char(text, state.cursor);
                            text.replace_range(char_to_byte(text, prev)..char_to_byte(text, state.cursor), "");
                            state.cursor = prev;
                            state.anchor = prev;
                            changed = true;
                        }
                    }
                    egui::Key::Delete => {
                        let (lo, hi) = (state.anchor.min(state.cursor), state.anchor.max(state.cursor));
                        if lo < hi {
                            text.replace_range(char_to_byte(text, lo)..char_to_byte(text, hi), "");
                            state.cursor = lo;
                            state.anchor = lo;
                            changed = true;
                        } else if state.cursor < text.chars().count() {
                            let next = next_grapheme_char(text, state.cursor);
                            text.replace_range(char_to_byte(text, state.cursor)..char_to_byte(text, next), "");
                            changed = true;
                        }
                    }
                    egui::Key::ArrowLeft | egui::Key::ArrowRight => {
                        let forward = if rtl_dir { key == egui::Key::ArrowLeft } else { key == egui::Key::ArrowRight };
                        let next_pos = if forward { next_grapheme_char(text, state.cursor) } else { prev_grapheme_char(text, state.cursor) };
                        state.cursor = next_pos;
                        if !modifiers.shift {
                            state.anchor = state.cursor;
                        }
                    }
                    egui::Key::Home => {
                        state.cursor = 0;
                        if !modifiers.shift {
                            state.anchor = 0;
                        }
                    }
                    egui::Key::End => {
                        state.cursor = text.chars().count();
                        if !modifiers.shift {
                            state.anchor = state.cursor;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    if changed {
        resp.mark_changed();
    }
    let (clusters, galley) = if changed { build_visual_clusters(text, is_rtl(), font_id, color, ui) } else { (clusters, galley) };
    let total_chars = text.chars().count();
    state.cursor = state.cursor.min(total_chars);
    state.anchor = state.anchor.min(total_chars);
    let caret_x_in_galley = visual_x_for_cursor(&clusters, state.cursor, total_chars);
    if galley.size().x > inner_rect.width() {
        let vis_start = state.scroll_x;
        let vis_end = state.scroll_x + inner_rect.width();
        if caret_x_in_galley < vis_start {
            state.scroll_x = caret_x_in_galley;
        } else if caret_x_in_galley > vis_end {
            state.scroll_x = caret_x_in_galley - inner_rect.width();
        }
        state.scroll_x = state.scroll_x.clamp(0.0, (galley.size().x - inner_rect.width()).max(0.0));
    } else {
        state.scroll_x = 0.0;
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, state));

    if opts.frame {
        let visuals = ui.style().interact(&resp);
        let stroke = if resp.has_focus() { ui.visuals().selection.stroke } else { visuals.bg_stroke };
        ui.painter().rect(rect, visuals.corner_radius, ui.visuals().text_edit_bg_color(), stroke, egui::StrokeKind::Inside);
    }

    let galley_pos = egui::pos2(inner_rect.left() + align_offset_x - state.scroll_x, inner_rect.center().y - galley.size().y * 0.5);
    let clip_painter = ui.painter_at(inner_rect.expand(1.0));
    if resp.has_focus() && state.anchor != state.cursor {
        let (lo, hi) = (state.anchor.min(state.cursor), state.anchor.max(state.cursor));
        let sel_fill = ui.visuals().selection.bg_fill;
        for c in &clusters {
            if c.char_end > lo && c.char_start < hi {
                let r = egui::Rect::from_min_max(egui::pos2(galley_pos.x + c.min_x, inner_rect.top()), egui::pos2(galley_pos.x + c.max_x, inner_rect.bottom()));
                clip_painter.rect_filled(r, 0.0, sel_fill);
            }
        }
    }
    clip_painter.galley(galley_pos, galley, color);
    if resp.has_focus() {
        let x = galley_pos.x + caret_x_in_galley;
        let stroke = ui.visuals().text_cursor.stroke;
        clip_painter.line_segment([egui::pos2(x, inner_rect.top() + 1.0), egui::pos2(x, inner_rect.bottom() - 1.0)], stroke);
    }

    let hint_shown = display(opts.hint_text).into_owned();
    let a11y_text = text.as_str();
    resp.widget_info(|| egui::WidgetInfo::text_edit(true, "", a11y_text, &hint_shown));
    resp
}

#[cfg(test)]
mod tests;
