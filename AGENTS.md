# LoopCraft — rules for agents and contributors

These rules apply to every human and AI contributor. `CLAUDE.md` holds the working instructions; this
file holds the rules that must never be broken. When the two disagree, this file wins.

Standards and learnings shared across the Crafting Apps live in `../craftrules` (checked out next to this
repo, or [storytold/craftrules](https://github.com/storytold/craftrules)). Read its `AGENTS.md` at the
start of a session, follow its standards, and contribute reusable learnings back there. Shared code goes
only in craft-libs (`standards/shared-libraries.md`); otherwise copy, don't depend.

## Never crash

People trust LoopCraft with hours of work, and often with a live audience. A malformed project, a damaged
or hostile audio or MIDI file, a missing sample, a bad control-channel or MCP argument, a vanished audio
device or a full disk must produce an error the user (or agent) can act on, never a crash, never a burst
of noise and never lost work. **This rule outranks feature work:** don't ship a feature by adding a panic
path, and fix a crash before building on top of it. Full standard:
[craftrules `standards/never-crash.md`](https://github.com/storytold/craftrules/blob/main/standards/never-crash.md).

- **Fail with `Result<T, E>`** through the crate's error type and propagate with `?`; add context rather
  than discarding it. A failed command leaves the project untouched (`Session::execute` restores it).
- **No panicking shortcuts in non-test code:** no `unwrap()`, `expect()`, `panic!`, `unreachable!`,
  `todo!` or `unimplemented!`. Use `?`, `ok_or(..)?`, `let … else`, `if let`, or `unwrap_or*` where a
  fallback is genuinely correct. Unfinished features return an error that says so.
- **No `unsafe`** (`unsafe_code = "forbid"` for the workspace), except in `crates/plugins`, the host for
  installed plugins: another maker's compiled code has only a C interface. Every call it makes into a
  plugin runs under its crash guard, and no other crate may use `unsafe` through it.
- **Every input-derived number is hostile.** Use `get()` instead of `[i]` when the position comes from a
  file, a user, an agent or arithmetic on those; use checked or saturating arithmetic for ticks, lengths
  and counts; guard division by zero; cap allocations sized by input (see `MAX_FRAMES` in `audiofile`).
- **Audio is never NaN and never louder than full scale.** Filters reset when their state goes
  non-finite; the mixer zeroes non-finite samples and clips the master. A bug must not hurt ears or
  speakers.
- **Third-party decoders are wrapped** (`audiofile::decode` catches a decoder panic and returns an error).
- **Don't cascade:** handle lock poisoning (`lock().unwrap_or_else(PoisonError::into_inner)`), and never
  block the audio callback on anything but the renderer lock.
- **Prove it:** every crash fix comes with a small synthetic regression test that failed before the fix.

Tests, benches and `xtask` may `unwrap()`; `clippy.toml` allows it in tests. Every crate carries
`#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo,
clippy::unreachable)]`; new crates start with it.

## 1. Assets: nothing from proprietary products; every asset licensed and attributed

This rule is absolute. Breaking it is the most serious mistake a contributor can make on this project.

**What counts as an asset:** any image, icon, cursor, logo, illustration, screenshot, font, sample, loop,
preset, soundfont, impulse response, wavetable, template, demo project, music, video, or other non-code
media. This covers files in the repository, bytes embedded in code (`include_bytes!`, base64, data URIs),
and data hard-coded to reproduce an asset (point lists traced from someone else's icon, a wavetable
copied from someone else's synth, note data transcribed from someone else's demo song).

1. **Never use iconography, images or other assets from proprietary products** (other music software,
   creative suites, their plugins and content packs), in any form:
   - no icons, cursors, logos, splash screens, UI artwork, skins or screenshots from any of them;
   - no samples, loops, presets, soundfonts, impulse responses, wavetables, plugin presets, templates or
     demo projects that ship with or are sold for those products (the "808 Kick" in an incumbent's
     install folder is not ours to use, however small);
   - no traced, redrawn, recoloured or "inspired-by" copies of their icons. Our icons may follow generic
     conventions (a play triangle, a record dot, piano keys, fader caps), but each must be drawn from
     scratch without reference to their artwork.
2. **Every asset must be open**: open-source licensed (MIT, Apache-2.0, BSD, ISC, zlib, SIL OFL…),
   public domain / CC0, or Creative Commons (CC BY or CC BY-SA; no NC/ND licences), **or** created by a
   contributor who owns it and licenses it to the project under the project licence (MIT OR Apache-2.0).
   If the licence is unknown or unclear, the asset does not go in. "Royalty-free" sample packs are not
   open licences unless their terms allow redistribution of the files themselves.
3. **Every asset needs an attribution sidecar.** Next to each asset file `X`, add `X.attribution` with:
   ```text
   asset:        <file name>
   title:        <what it is>
   author:       <creator / copyright holder>
   source:       <URL, or "original work" for contributor-made assets>
   license:      <SPDX id or licence name>
   license-file: <path to the licence text, if the licence requires shipping it>
   added:        <YYYY-MM-DD> by <contributor>
   notes:        <how it was made or modified; for screenshots, what is shown>
   ```
   Also add one line for the asset to [`ATTRIBUTION.md`](ATTRIBUTION.md). `cargo xtask assets` (part of
   `cargo xtask ci`) fails if any asset lacks a sidecar or index entry.
4. **Screenshots** in the repo may show only LoopCraft (or other open projects), with music we wrote or
   media that is itself openly licensed. Never commit screenshots of any proprietary product.
5. **Local reference material stays local.** Reference screenshots and notes on the incumbent live only
   in `plan/reference/` (gitignored). They must never be committed, bundled, embedded, traced or shipped.
6. **Code-drawn and synthesised assets** (icons and controls in `crates/ui-egui`, the drum synth in
   `crates/audio`, the demo song in `crates/engine/src/demo.rs`) are original work under the project
   licence and are listed in `ATTRIBUTION.md`. Prefer synthesis over samples: it needs no licence.
7. **When in doubt, leave it out** and draw, synthesise or compose it yourself.
8. **The one exception: first-party ArtCraft brand marks.** The ArtCraft name and logos in `docs/brand/`
   are trademarks of the ArtCraft Team, not open source, usable only unmodified and only in the context
   of LoopCraft under `docs/brand/LICENSE-brand.txt` (forks and modified versions must remove them). They
   still need a sidecar and an `ATTRIBUTION.md` row (licence `LicenseRef-ArtCraft-Trademark`). No other
   non-open asset is allowed, and this exception never covers third-party marks (Discord, GitHub and
   other logos stay out; draw a generic icon instead).
9. **Fonts:** the UI face is Roboto Condensed (OFL, variable), bundled in `assets/fonts/`. Proprietary system fonts (Segoe UI, San
   Francisco) are never bundled. Further fonts are added to [storytold/craft-fonts](https://github.com/storytold/craft-fonts), never to this
   repo (craftrules `standards/fonts.md`); LoopCraft builds and runs without it.

## 2. Clean-room code

- Never read, disassemble, decompile or copy anything inside the incumbent's install folder or its
  plugins; file names and listings only. Observe behaviour by using the app; never capture its account,
  store or cloud screens, or the user's own projects.
- **Familiar layout, our own pixels.** The owner wants LoopCraft to feel like the incumbent to the hands and
  the eye: the same arrangement of toolbar, browser, channel rack, mixer and playlist, a similar tone and
  density. That is layout and convention, which we may follow. What we never do is take their artwork:
  every icon, control, colour token and font is drawn or chosen by us in `crates/ui-egui/src/theme.rs` and
  `widgets.rs`, nothing is traced or sampled from their screens, and their product and plugin names, logos
  and screenshots stay out (§1).
- The plugin names of the incumbent are its trademarks: our instruments and effects carry our own names
  (Triple Osc, Drum Synth, Pluck…), described by what they do.
- Never copy GPL/LGPL/AGPL code (LMMS, Ardour, Audacity, ZynAddSubFX, Hydrogen, Rubber Band, FluidSynth,
  FFmpeg…).
- Implement DSP from textbooks and papers, and formats from public specifications (RIFF/WAVE, Standard
  MIDI Files, SoundFont 2, the FLAC and Ogg specs). Record the reference in the crate or module docs.
  Proprietary project formats are read only from published, independent format notes, never from the
  vendor's code, and only after the owner approves the scope.
- Dependencies must use permissive licences: MIT/Apache-2.0/BSD/ISC/Zlib/Unicode/CC0/BSL-1.0, or
  MPL-2.0 used unmodified (the `symphonia` decoders).
- **Do not use Tauri, a webview or any JavaScript.** The UI is egui; the web build is the same Rust
  compiled to WebAssembly.

## 3. Engineering rules

See `CLAUDE.md`: pure Rust, dependency layering (`cargo xtask layers`), everything is a command,
everything is agent-drivable, the UI crate is swappable, and the quality gates (`cargo xtask ci`) before
every commit.

The parity report's `Headless` column ([RFC-0052](https://github.com/storytold/craft-contrib/blob/main/rfcs/0052-headless-reach.md)) is computed by
`cargo xtask parity`: an action is `yes` only when its id is an engine command (what `loopcraft-cli` and the MCP
server load), never because a `LINKS` entry or the UI makes it live. Other actions take their `no`/`partial` value and
`reach:` (`window`, `os`, `engine-gap`) from `HEADLESS` in `crates/engine/src/catalog.rs`, or read `unknown`. When a
command lands, delete its mark; a test fails on a stale one.

## See also

- [ROADMAP.md](ROADMAP.md): where LoopCraft stands, the honest parity estimate and what comes next
- [docs/parity.md](docs/parity.md): the generated menu-parity report
- [docs/architecture.md](docs/architecture.md): layers, data model, commands, audio engine
- [docs/agents.md](docs/agents.md): driving LoopCraft over MCP, the CLI and the control channel
- [ATTRIBUTION.md](ATTRIBUTION.md): asset index

## Shared Craft libraries

Before adding or changing reusable file-format, codec, protocol or UI code, check [craft-libs](https://github.com/storytold/craft-libs) and existing contributor work; reuse its public APIs or extend the appropriate shared library instead of adding an app-local duplicate, keeping app-specific policy and model mapping local and preserving compatibility, security limits and regression coverage.
