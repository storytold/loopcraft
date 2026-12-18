# Localization & RTL Support

LoopCraft localizes its egui interface through [`crates/ui-egui/src/i18n.rs`](../crates/ui-egui/src/i18n.rs), backed by the shared [`craft-i18n`](https://github.com/storytold/craft-libs) runtime and Unicode Bidirectional Algorithm (`unicode-bidi`) display reordering.

## Architecture

- **Logical lookup vs. visual display**: `tl!`, `i18n::t`, `i18n::fmt`, and `i18n::trn` always return logical UTF-8 strings so placeholder substitution, command filtering, and AccessKit accessibility labels stay in logical reading order. `i18n::display` / `i18n::visual_rtl` runs UAX #9 paragraph-level RTL reordering only at egui paint boundaries (`Painter::text`, `widgets::label`, `widgets::text_button`, `widgets::menu_row`, `widgets::window`, and `i18n::label` / `i18n::button`).
- **Preferences and tag normalization**: `prefs::Prefs::language` (`"auto"` by default, or `"en"` / `"he"`) is mapped and clamped cleanly via `prefs::normalize_language_code`. Retired ISO 639-1 subtags (`iw` -> `he`, `ji` -> `yi`, `in` -> `id`) are normalized while preserving script, region, encoding, and modifier suffixes.
- **RTL layout mirroring**: Menus, toolbars, Settings, Welcome, Export, MIDI Import, Updates, Plugin Picker, Browser dock/tabs, Channel Rack controls, Drum Pads headers, Mixer strip header/routing, and Playlist/Marker headers adapt alignment and horizontal flow in RTL while keeping audio timelines (Playlist grid, Piano roll, Automation editor curves, Waveforms, Meters) naturally left-to-right in time.
- **Fonts**: `theme::install_fonts` appends a macOS/Linux/Windows system Hebrew fallback face cleanly when present so Hebrew text renders without missing-glyph boxes.
- **macOS bundle metadata**: [`packaging/macos/Info.plist.in`](../packaging/macos/Info.plist.in) declares `CFBundleLocalizations` (`en`, `he`).

## Hebrew (`he`) Catalog Provenance

The embedded Hebrew catalog at [`crates/ui-egui/src/i18n/he.tsv`](../crates/ui-egui/src/i18n/he.tsv) was written clean-room:

- **Attribution**: Hebrew translations by Hagai Baram (@hrb9), AI-assisted, clean-room — written directly from the English UI strings and ordinary Hebrew computing and music production terminology, without consulting or copying any external product's localization, string table, or translated UI.
- **Catalog rules**:
  - Three TAB-separated columns (`context <TAB> source <TAB> translation`).
  - Zero BiDi control characters inside catalog strings (reordering and LTR token isolation for `-700`, `+35`, `.loopproj`, and `.sf2` happen at paint time).
  - Three CLDR Hebrew plural forms (`one|two|other`) under `@plural`.
  - Complete source/table coverage and zero dead keys verified automatically by unit tests in `crates/ui-egui/src/i18n/tests.rs`.
