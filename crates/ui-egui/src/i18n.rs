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
    let (i18n, problems) = I18n::new(CRAFT_I18N, &["he"]);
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
                for grapheme in slice.graphemes(true).rev() {
                    let mut chars = grapheme.chars().filter(|ch| !is_bidi_control(*ch)).peekable();
                    if let Some(first) = chars.next() {
                        if chars.peek().is_none() {
                            out.push(mirror_bracket(first));
                        } else {
                            out.push(first);
                            out.extend(chars);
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

/// Draws an `egui` button enabled when `enabled`, with visual RTL text and a logical AccessKit label.
pub fn enabled_button(ui: &mut egui::Ui, enabled: bool, logical_label: &str) -> egui::Response {
    let shown = display(logical_label);
    let resp = ui.add_enabled(enabled, egui::Button::new(shown.as_ref()));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, logical_label));
    resp
}

#[cfg(test)]
mod tests;
