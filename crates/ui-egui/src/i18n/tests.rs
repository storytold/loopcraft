use std::collections::BTreeSet;
use std::path::PathBuf;

use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use loopcraft_dsp::edit::CURVES;
use loopcraft_engine::audioedit::{EDITS, PROCESSES};
use loopcraft_engine::pianoroll::{CHORDS, SCALES};
use loopcraft_engine::songs::DEMOS;
use loopcraft_engine::templates::TEMPLATES;
use loopcraft_engine::views::{Snap, TOOLBARS};
use loopcraft_engine::{COMMANDS, LINKS, Session, prefs};
use loopcraft_project::perform::{LaunchMode, Quantize};
use loopcraft_project::{ChannelSettings, CurveMode, LfoShape, MarkerKind, PluginKind};

use super::*;
use crate::rig::Rig;

const HE_TSV: &str = include_str!("he.tsv");

struct LangGuard(Lang);

impl Drop for LangGuard {
    fn drop(&mut self) {
        set_current(self.0);
    }
}

fn with_hebrew() -> LangGuard {
    let prev = current();
    let he = hebrew().expect("hebrew locale offered");
    set_current(he);
    LangGuard(prev)
}

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_he_tsv() -> (BTreeSet<String>, BTreeSet<String>, Vec<(String, String, String)>) {
    let mut regular = BTreeSet::new();
    let mut plurals = BTreeSet::new();
    let mut rows = Vec::new();
    for line in HE_TSV.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        assert!(parts.len() >= 3, "malformed TSV row: {line:?}");
        let ctx = parts[0].to_string();
        let src = unescape_tsv(parts[1]);
        let dst = unescape_tsv(parts[2]);
        assert!(!dst.chars().any(is_bidi_control), "BiDi control character found in he.tsv row {src:?}");
        if ctx.is_empty() {
            regular.insert(src.clone());
        } else if ctx == "@plural" {
            plurals.insert(src.clone());
        }
        rows.push((ctx, src, dst));
    }
    (regular, plurals, rows)
}

fn unescape_rust_lit(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 2;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            continue;
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        collapsed.push(ch);
        i += ch.len_utf8();
    }
    let mut out = String::with_capacity(collapsed.len());
    let mut chars = collapsed.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('u') => {
                    if chars.peek() == Some(&'{') {
                        chars.next();
                        let mut hex = String::new();
                        for h in chars.by_ref() {
                            if h == '}' {
                                break;
                            }
                            hex.push(h);
                        }
                        if let Ok(code) = u32::from_str_radix(&hex, 16)
                            && let Some(uc) = char::from_u32(code)
                        {
                            out.push(uc);
                        }
                    }
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn extract_quoted_lit(src: &str, start_quote: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    if bytes.get(start_quote) != Some(&b'"') {
        return None;
    }
    let mut i = start_quote + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some((unescape_rust_lit(&src[start_quote + 1..i]), i + 1));
        }
        i += 1;
    }
    None
}

fn skip_ws(src: &str, mut i: usize) -> usize {
    let bytes = src.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn scan_ui_calls(text: &str, regular: &mut BTreeSet<String>, plurals: &mut BTreeSet<String>) {
    for pat in ["i18n::tl!(", "i18n::t(", "i18n::fmt("] {
        let mut from = 0;
        while let Some(pos) = text[from..].find(pat) {
            let start = skip_ws(text, from + pos + pat.len());
            if let Some((lit, end)) = extract_quoted_lit(text, start) {
                regular.insert(lit);
                from = end;
            } else {
                from = from + pos + pat.len();
            }
        }
    }
    let mut from = 0;
    while let Some(pos) = text[from..].find("i18n::tr(") {
        let after = from + pos + "i18n::tr(".len();
        if let Some(comma) = text[after..].find(',') {
            let start = skip_ws(text, after + comma + 1);
            if let Some((lit, end)) = extract_quoted_lit(text, start) {
                regular.insert(lit);
                from = end;
                continue;
            }
        }
        from = after;
    }
    from = 0;
    while let Some(pos) = text[from..].find("i18n::trn(") {
        let after = from + pos + "i18n::trn(".len();
        if let Some(c1) = text[after..].find(',') {
            let q1 = skip_ws(text, after + c1 + 1);
            if let Some((one, end1)) = extract_quoted_lit(text, q1) {
                let c2 = skip_ws(text, end1);
                if text.as_bytes().get(c2) == Some(&b',') {
                    let q2 = skip_ws(text, c2 + 1);
                    if let Some((other, end2)) = extract_quoted_lit(text, q2) {
                        plurals.insert(format!("{one}|{other}"));
                        from = end2;
                        continue;
                    }
                }
            }
        }
        from = after;
    }
}

fn title_slug(slug: &str) -> String {
    let spaced = slug.replace('-', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn needs_catalog_entry(s: &str) -> bool {
    if s.trim().is_empty() {
        return false;
    }
    if s.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '−' | '-' | '/' | ' ')) {
        return false;
    }
    !matches!(
        s,
        "-0.3 dB"
            | "-1 dB"
            | "-3 dB"
            | "0 dB"
            | "44.1 kHz"
            | "48 kHz"
            | "88.2 kHz"
            | "96 kHz"
            | "128 kbit/s"
            | "160 kbit/s"
            | "192 kbit/s"
            | "256 kbit/s"
            | "320 kbit/s"
    )
}

#[test]
fn catalog_checks_pass_with_zero_problems() {
    let problems = I18N.check_all();
    assert!(problems.is_empty(), "catalog problems: {problems:?}");
    let he = hebrew().expect("Hebrew locale should be offered");
    assert_eq!(code(he), "he");
    assert_eq!(I18N.name(he), "עברית");
    assert!(is_rtl_lang(he));
    assert!(!is_rtl_lang(Lang::EN));
}

#[test]
fn all_ui_strings_and_static_tables_covered_with_zero_dead_keys() {
    let mut expected_regular = BTreeSet::new();
    let mut expected_plurals = BTreeSet::new();

    // 1. UI source calls
    let src_dir = crate_root().join("src");
    for entry in std::fs::read_dir(&src_dir).expect("read ui-egui/src") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.starts_with("tests") || matches!(name, "rig.rs" | "perf.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read source");
        let non_test = text.split("#[cfg(test)]").next().unwrap_or(&text);
        scan_ui_calls(non_test, &mut expected_regular, &mut expected_plurals);
    }

    // 2. Engine & project tables
    for cmd in COMMANDS.iter() {
        expected_regular.insert(cmd.label.to_string());
        for seg in cmd.menu.split('/').filter(|s| !s.is_empty()) {
            expected_regular.insert(seg.to_string());
        }
    }
    for (_, label, _) in LINKS {
        expected_regular.insert((*label).to_string());
    }
    for (_, label) in TOOLBARS {
        expected_regular.insert((*label).to_string());
    }
    for tmpl in TEMPLATES {
        expected_regular.insert(tmpl.title.to_string());
    }
    for demo in DEMOS {
        expected_regular.insert(demo.title.to_string());
        expected_regular.insert(demo.about.to_string());
    }
    for kind in PluginKind::ALL {
        expected_regular.insert(kind.label().to_string());
        for &(page, _) in kind.pages() {
            expected_regular.insert(page.to_string());
        }
        for param in kind.params() {
            expected_regular.insert(param.name.to_string());
            for choice in param.choices {
                expected_regular.insert((*choice).to_string());
            }
        }
    }
    for setting in ChannelSettings::FIELDS {
        expected_regular.insert(setting.desc.name.to_string());
        for choice in setting.desc.choices {
            expected_regular.insert((*choice).to_string());
        }
    }
    for &(_, label) in &MarkerKind::ACTIONS {
        expected_regular.insert(label.to_string());
    }
    for q in Quantize::ALL {
        expected_regular.insert(q.label().to_string());
    }
    for mode in CurveMode::ALL {
        expected_regular.insert(mode.label().to_string());
    }
    for mode in LaunchMode::ALL {
        expected_regular.insert(mode.label().to_string());
    }
    for shape in LfoShape::ALL {
        expected_regular.insert(shape.label().to_string());
    }
    for snap in [Snap::Auto, Snap::Step, Snap::Beat, Snap::Bar, Snap::None] {
        expected_regular.insert(snap.label().to_string());
    }
    for &(_, caption, hint) in EDITS.iter().chain(PROCESSES.iter()) {
        expected_regular.insert(caption.to_string());
        expected_regular.insert(hint.to_string());
    }
    for &(_, _, label) in &CURVES {
        expected_regular.insert(label.to_string());
    }
    for &(chord, _) in CHORDS {
        expected_regular.insert(title_slug(chord));
    }
    for &(scale, _) in SCALES {
        expected_regular.insert(title_slug(scale));
    }
    for tool in crate::pianotools::TOOLS {
        expected_regular.insert(tool.label.to_string());
        for &(_, name, input) in tool.fields {
            if !name.is_empty() {
                expected_regular.insert(name.to_string());
            }
            if let crate::pianotools::Input::Choice(choices) = input {
                for choice in choices {
                    expected_regular.insert((*choice).to_string());
                }
            }
        }
    }
    for s in [
        "Charcoal",
        "Dark",
        "Light",
        "Velocity",
        "Pan",
        "Pitch",
        "Shift",
        "Fine pitch",
        "Tall",
        "Regular",
        "Compact",
        "Waveform",
        "Spectrum",
        "Tuner",
        "Loudness",
        "Create automation clip",
        "Link to controller…",
        "Reset this track",
        "Route to this track only",
        "Sidechain to this track",
        "Send to this track",
        "Tap tempo",
        "Octave up (Ctrl+Up)",
        "Octave down (Ctrl+Down)",
        "Semitone up (Shift+Up)",
        "Semitone down (Shift+Down)",
        "Draw: click to add a note (or the stamp), drag to move it or its right edge to resize",
        "Paint: drag to lay down a run of notes on the snap grid",
        "Delete: click or drag over notes to remove them",
        "Mute: click a note to silence it or bring it back",
        "Select: drag a box around notes, click one to pick it",
        "Slice: click a note to cut it in two",
        "Draw: click to place the selected pattern, drag a clip to move it or an edge to resize",
        "Paint: drag to lay copies of the selected pattern end to end along a track",
        "Delete: click or drag over clips to remove them",
        "Mute: click a clip to mute or unmute it",
        "Slice: click a clip to cut it in two at the grid",
        "Select: drag a box around clips, click one to pick it, drag the selection to move it",
        "Add or move an automation point",
        "Write",
    ] {
        expected_regular.insert(s.to_string());
    }

    let expected_regular: BTreeSet<String> = expected_regular.into_iter().filter(|s| needs_catalog_entry(s)).collect();
    let (catalog_regular, catalog_plurals, _) = parse_he_tsv();

    let missing: Vec<_> = expected_regular.difference(&catalog_regular).collect();
    let dead: Vec<_> = catalog_regular.difference(&expected_regular).collect();
    let missing_pl: Vec<_> = expected_plurals.difference(&catalog_plurals).collect();
    let dead_pl: Vec<_> = catalog_plurals.difference(&expected_plurals).collect();

    assert!(missing.is_empty(), "missing he.tsv entries ({}): {missing:?}", missing.len());
    assert!(dead.is_empty(), "dead he.tsv entries ({}): {dead:?}", dead.len());
    assert!(missing_pl.is_empty(), "missing @plural entries: {missing_pl:?}");
    assert!(dead_pl.is_empty(), "dead @plural entries: {dead_pl:?}");
}

#[test]
fn legacy_tags_and_language_preference_normalize() {
    assert_eq!(normalize_legacy_tag("iw"), "he");
    assert_eq!(normalize_legacy_tag("IW-IL"), "he-IL");
    assert_eq!(normalize_legacy_tag("iw_IL.UTF-8"), "he_IL.UTF-8");
    assert_eq!(normalize_legacy_tag("ji"), "yi");
    assert_eq!(normalize_legacy_tag("in"), "id");
    assert_eq!(normalize_legacy_tag("he-IL"), "he-IL");

    assert_eq!(prefs::normalize_language_code("iw"), "he");
    assert_eq!(prefs::normalize_language_code("iw_IL.UTF-8"), "he");
    assert_eq!(prefs::normalize_language_code("AUTO"), "auto");
    assert_eq!(prefs::normalize_language_code(""), "auto");

    let he = hebrew().expect("he locale");
    assert_eq!(resolve_with("iw", &|_| None), he);
    assert_eq!(resolve_with("he-IL", &|_| None), he);
    assert_eq!(resolve_with("auto", &|k| (k == "LANG").then(|| "iw_IL.UTF-8".into())), he);
    assert_eq!(resolve_with("en", &|k| (k == "LANG").then(|| "he_IL.UTF-8".into())), Lang::EN);
}

#[test]
fn is_rtl_code_respects_rfc5646_subtags_and_rejects_private_or_irregular() {
    for tag in ["he", "iw", "he-IL", "ar", "ar-SA", "fa", "ur", "yi", "sd-Arab", "uz-Arab-AF", "en-Hebr", "az-arab-ir"] {
        assert!(is_rtl_code(tag), "expected RTL for {tag:?}");
    }
    for tag in ["", "en", "en-US", "fr", "ja", "x-he", "x-arab", "i-klingon", "i-enochian", "en-x-he"] {
        assert!(!is_rtl_code(tag), "expected LTR for {tag:?}");
    }
}

#[test]
fn hebrew_cldr_plural_forms_resolve_all_three_categories() {
    let _guard = with_hebrew();
    assert_eq!(trn(1, "{n} bar", "{n} bars"), "1 תיבה");
    assert_eq!(trn(2, "{n} bar", "{n} bars"), "2 תיבות");
    assert_eq!(trn(5, "{n} bar", "{n} bars"), "5 תיבות");
    assert_eq!(trn(20, "{n} bar", "{n} bars"), "20 תיבות");
    assert_eq!(trn(21, "{n} bar", "{n} bars"), "21 תיבות");
    assert_eq!(trn(0, "{n} bar", "{n} bars"), "0 תיבות");
}

#[test]
fn visual_rtl_preserves_ltr_tokens_brackets_and_keeps_logical_helpers_clean() {
    let _guard = with_hebrew();
    assert_eq!(t("Save"), "שמירה");
    assert!(!t("Save").chars().any(is_bidi_control));

    let neg = visual_rtl("ערך -700 ו-+35 בקובץ .loopproj");
    assert!(neg.contains("-700"), "negative number fractured in {neg:?}");
    assert!(neg.contains("+35"), "signed number fractured in {neg:?}");
    assert!(neg.contains(".loopproj"), "dot-prefixed extension fractured in {neg:?}");

    let latin_parens = visual_rtl("שמירה (Ctrl+S)");
    assert!(!latin_parens.chars().any(is_bidi_control));
    assert!(latin_parens.contains("Ctrl+S"));

    // Latin-first paths and URLs keep LTR paragraph order instead of reversing segments.
    assert_eq!(visual_rtl("/Users/demo/שיר.loopproj"), "/Users/demo/ריש.loopproj");
    assert_eq!(visual_rtl("https://example.com/עברית"), "https://example.com/תירבע");

    // Mixed Hebrew -> Latin -> Hebrew keeps the middle Latin run in LTR order (byte-indexed levels).
    assert_eq!(visual_rtl("שלום World עברית"), "תירבע World םולש");

    // Combining marks (niqqud) and ZWJ emoji clusters stay attached to their base characters.
    assert_eq!(visual_rtl("\u{05E9}\u{05C1}\u{05B8}\u{05DC}\u{05D5}\u{05B9}\u{05DD}"), "\u{05DD}\u{05D5}\u{05B9}\u{05DC}\u{05E9}\u{05C1}\u{05B8}");
    assert_eq!(visual_rtl("שיר 👨‍👩‍👧 שלום"), "םולש 👨‍👩‍👧 ריש");
}

#[test]
fn rtl_menu_row_preserves_rich_layout_job_without_double_reordering() {
    let _guard = with_hebrew();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let mut job = egui::text::LayoutJob::default();
    let primary = crate::theme::TEXT();
    let dim = crate::theme::TEXT_DIM();
    job.append(&display("שיר"), 0.0, egui::TextFormat { font_id: crate::theme::font(13.0), color: primary, ..Default::default() });
    job.append(&display("לא קיים עוד"), 12.0, egui::TextFormat { font_id: crate::theme::font(13.0), color: dim, ..Default::default() });
    let mut painted_galley_texts = Vec::new();
    let mut out = ctx.run_ui(
        egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 200.0))), ..Default::default() },
        |ui| {
            let _ = crate::widgets::menu_row(ui, crate::widgets::MenuRow::new(job.clone()), egui::Sense::click());
        },
    );
    out.textures_delta.clear();
    for clipped in out.shapes {
        if let egui::epaint::Shape::Text(t) = clipped.shape {
            painted_galley_texts.push((
                t.galley.job.sections.len(),
                t.galley.job.text.clone(),
                t.galley.job.sections.iter().map(|s| (s.leading_space, s.format.color)).collect::<Vec<_>>(),
            ));
        }
    }
    assert!(
        painted_galley_texts.iter().any(|(secs, text, meta)| *secs == 2
            && text == "רישדוע םייק אל"
            && meta[1].0 == 12.0
            && meta[0].1 == primary
            && meta[1].1 == dim),
        "expected LayoutJob sections, spacing, and colors preserved without double-reordering, got: {painted_galley_texts:?}"
    );
}

#[test]
fn default_ui_font_covers_hebrew_glyphs() {
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
    out.textures_delta.clear();
    ctx.fonts_mut(|fonts| {
        let font_id = crate::theme::font(14.0);
        for ch in ['א', 'ב', 'ג', 'ש', 'ת'] {
            let width = fonts.glyph_width(&font_id, ch);
            assert!(width > 0.0, "missing Hebrew glyph width for {ch:?}");
        }
    });
}

#[test]
fn rtl_accesskit_logical_labels_and_mirrored_layout() {
    let mut session = Session::default();
    session.view.settings = Some(prefs::Tab::General);
    let mut rig = Rig::with(session, 0.25);
    rig.run("options.set", serde_json::json!({"language": "he"}));
    rig.h.step();

    // Window stays open and language control + Reset use logical Hebrew labels in AccessKit.
    let _reset = rig.h.get_by_role_and_label(Role::Button, "שחזור ברירות מחדל");

    // Verify RTL mirroring on settings tabs: first tab (Audio) should sit to the right of last tab (Keyboard).
    let tab0 = rig.rect("settings.tab.audio");
    let tab4 = rig.rect("settings.tab.keyboard");
    assert!(tab0.left() > tab4.left(), "expected settings tabs right-to-left in Hebrew: tab0={tab0:?}, tab4={tab4:?}");

    // Ensure process-wide language preference resets back to auto for sibling tests.
    rig.run("options.set", serde_json::json!({"language": "auto"}));
    set_current(Lang::EN);
}

#[test]
fn ui_sources_route_widgets_through_i18n_and_shared_wrappers() {
    let src_dir = crate_root().join("src");
    for entry in std::fs::read_dir(&src_dir).expect("read ui-egui/src") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.starts_with("tests") || matches!(name, "rig.rs" | "perf.rs" | "i18n.rs" | "widgets.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read source");
        let non_test = text.split("#[cfg(test)]").next().unwrap_or(&text);
        for (idx, line) in non_test.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            for bare in ["ui.button(", "egui::Button::new("] {
                assert!(!trimmed.contains(bare), "{name}:{} uses bare {bare}: {trimmed}", idx + 1);
            }
            if trimmed.contains("ui.label(") {
                assert!(trimmed.contains("i18n::display"), "{name}:{} uses ui.label without i18n::display: {trimmed}", idx + 1);
            }
            if trimmed.contains("egui::Window::new(") {
                assert!(trimmed.contains("i18n::display"), "{name}:{} uses Window::new without i18n::display: {trimmed}", idx + 1);
            }
        }
    }
}
