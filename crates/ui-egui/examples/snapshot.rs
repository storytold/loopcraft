//! Headless UI snapshot: runs the real [`LoopcraftApp`] without a window (egui_kittest + wgpu) and
//! writes PNGs, so agents can look at the UI at any time without stealing focus.
//!
//! ```text
//! cargo run -p loopcraft-ui-egui --example snapshot -- [--out ui.png] [--size 1600x900] [--scale 1]
//!     [--empty] [--script steps.jsonl | --step '<json>']... [--stdin]
//!     [--recover-fixture] [--plugin-fixture '<json>'] [--audio-fixture '<json>'] [--midi-fixture '<json>']
//! ```
//!
//! With `--stdin` it then keeps reading steps from stdin, one JSON line at a time, answering each on
//! stdout before reading the next, so a driver script can react to replies (rects from `ui.widgets`).
//!
//! Each step is a control-channel request (`{"method":"ui.click","params":{"id":"rack.0.step4"}}`,
//! see `crates/ui-egui/src/control.rs`), run in order. The extra method
//! `{"method":"snap","params":{"path":"x.png"}}` writes an intermediate snapshot, and beside it
//! `x.png.access.json`, the access tree as `ui.inspect` reports it. Replies are printed to stdout
//! as JSON lines. File dialogs are answered by a scripted file service: `ui.pick` queues the
//! answer of the next one and `ui.drop` drops files on the window; a pick nothing answered is
//! cancelled.
//!
//! The fixtures stand in for what a desktop has:
//! - `--recover-fixture` leaves a recovery copy of unsaved work behind before the app starts, so it
//!   opens with the offer to recover it;
//! - `--plugin-fixture <json>` gives the app a plugin host of the scanner state, entries and
//!   editor answers the spec describes;
//! - `--audio-fixture <json>` and `--midi-fixture <json>` keep capture devices the steps attach
//!   (`harness.attachAudioOutput` and the like), as production attaches them once the Settings
//!   window is open; a step such a fixture answers is not sent to the control channel.
//!
//! Nothing plays the song here: `{"method":"harness.advance","params":{"seconds":0.5}}` is the
//! clock, and moves the playhead of a song that plays by that much. It is the clock of exports and
//! bounces started from the UI too: they render a slice a frame, and that much more per advance.

#[path = "fixtures/audio.rs"]
mod audio_fixture;
#[path = "fixtures/midi.rs"]
mod midi_fixture;
#[path = "fixtures/plugins.rs"]
mod plugin_fixture;

use std::io::Write;
use std::sync::{Arc, mpsc};

use craft::automation::access;
use craft::automation::control::{ControlChannel, ControlRequest, result_reply};
use craft::host::ScriptedFiles;
use craft::ui::runtime::windows::WindowHost;
use egui_kittest::Harness;
use loopcraft_engine::Session;
use loopcraft_ui_egui::LoopcraftApp;
use serde_json::{Value, json};

/// Frames run after each step: enough for queued pointer events (one per frame) to play back.
const SETTLE_FRAMES: usize = 24;

/// Where a run keeps its preferences and recovery copy: its own, never the user's or another run's.
fn data_root() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("loopcraft-snapshot-{}", std::process::id()))
}

/// Ends a run that cannot go on, leaving no data behind.
fn fail(message: &str) -> ! {
    let _ = std::fs::remove_dir_all(data_root());
    eprintln!("{message}");
    std::process::exit(1);
}

fn settle(h: &mut Harness<'_, LoopcraftApp>) {
    for _ in 0..SETTLE_FRAMES {
        // kittest doesn't call `raw_input_hook`; the app's pre-input step runs here, once a frame
        // before its passes. A frame's events go in together: queued one by one, the harness gives
        // each a frame of its own, which pulls the two clicks of a double-click too far apart.
        let ctx = h.ctx.clone();
        let mut raw = std::mem::take(h.input_mut());
        h.state_mut().before_input(&ctx, &mut raw);
        *h.input_mut() = raw;
        h.step();
    }
}

fn snap(h: &mut Harness<'_, LoopcraftApp>, path: &str) -> Result<(), String> {
    let img = h.render()?;
    img.save(path).map_err(|e| format!("{path}: {e}"))?;
    // Every node, not the first page `ui.inspect` gives by default.
    let tree = access::inspect(&WindowHost::of(&h.ctx), egui::ViewportId::ROOT, &json!({"limit": u64::MAX}))?;
    let beside = format!("{path}.access.json");
    let text = serde_json::to_string_pretty(&tree).map_err(|e| e.to_string())?;
    std::fs::write(&beside, text).map_err(|e| format!("{beside}: {e}"))?;
    println!("{}", json!({"snapshot": path, "width": img.width(), "height": img.height()}));
    Ok(())
}

/// A fixture's JSON spec from the command line.
fn spec(arg: &str, text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("{arg}: {e}"))
}

fn run() -> Result<(), String> {
    let (mut out, mut size, mut scale, mut demo, mut steps) = ("ui.png".to_string(), (1600.0, 900.0), 1.0, true, Vec::<Value>::new());
    let mut interactive = false;
    let mut recover = false;
    let (mut plugins, mut audio, mut midi) = (None, None, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--out" => out = value()?,
            "--size" => {
                let v = value()?;
                let (w, h) = v.split_once('x').ok_or("--size WxH")?;
                size = (w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?);
            }
            "--scale" => scale = value()?.parse().map_err(|_| "bad --scale")?,
            "--empty" => demo = false,
            "--stdin" => interactive = true,
            "--step" => steps.push(serde_json::from_str(&value()?).map_err(|e| format!("--step: {e}"))?),
            "--script" => {
                let path = value()?;
                let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
                for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//")) {
                    steps.push(serde_json::from_str(line).map_err(|e| format!("{path}: {e}: {line}"))?);
                }
            }
            "--recover-fixture" => recover = true,
            "--plugin-fixture" => plugins = plugin_fixture::install(&spec(&arg, &value()?)?),
            "--audio-fixture" => audio = audio_fixture::AudioFixture::install(&spec(&arg, &value()?)?),
            "--midi-fixture" => midi = midi_fixture::MidiFixture::install(&spec(&arg, &value()?)?),
            _ => {
                return Err("usage: snapshot [--out ui.png] [--size WxH] [--scale 1] [--empty] [--script f.jsonl | --step json]... [--stdin] \
                            [--recover-fixture] [--plugin-fixture json] [--audio-fixture json] [--midi-fixture json]"
                    .into());
            }
        }
    }
    if recover {
        // Unsaved work of a session that did not end cleanly: its recovery copy is in this run's data root.
        let mut left = Session::default();
        left.execute("transport.tempo", &json!({"bpm": 140})).map_err(|e| e.to_string())?;
        left.autosave().map_err(|e| e.to_string())?;
    }
    let mut session = Session::default();
    // An export or a bounce moves with the frames and `harness.advance`, so a script sees the same every run.
    session.jobs.sliced = true;
    if demo {
        session.execute("file.openDemo", &json!({})).map_err(|e| e.to_string())?;
    }
    let (tx, rx) = mpsc::channel::<ControlRequest>();
    let files: Arc<dyn craft::host::Files> = Arc::new(ScriptedFiles::new());
    let mut harness = Harness::builder().with_size(egui::vec2(size.0, size.1)).with_pixels_per_point(scale).wgpu().build_eframe(move |cc| {
        WindowHost::of(&cc.egui_ctx).keep_access_tree();
        let app = match LoopcraftApp::new(session).install(cc) {
            Ok(app) => app.with_custom_chrome(),
            Err(e) => fail(&format!("the framework does not install: {e}")),
        };
        let mut app = if recover { app.with_recovery() } else { app };
        app.attach_control(ControlChannel::new(rx), None);
        app.attach_files(files);
        if let Some(host) = plugins {
            app.attach_plugin_host(host);
        }
        app
    });
    settle(&mut harness);
    let mut run_step = |step: Value| -> Result<(), String> {
        let method = step["method"].as_str().unwrap_or_default().to_string();
        let params = step.get("params").cloned().unwrap_or(json!({}));
        if method == "snap" {
            return snap(&mut harness, params["path"].as_str().unwrap_or("snap.png"));
        }
        // A step a fixture answers is the fixture's; the rest go to the app's control channel.
        let mut handled = audio.as_mut().and_then(|fixture| fixture.handle(harness.state_mut(), &method, &params));
        if handled.is_none() {
            handled = midi.as_mut().and_then(|fixture| fixture.handle(harness.state_mut(), &method, &params));
        }
        if let Some(result) = handled {
            settle(&mut harness);
            println!("{}", json!({"method": method, "reply": result_reply(result)}));
            return Ok(());
        }
        let (request, replies) = ControlRequest::new(method.clone(), params);
        tx.send(request).map_err(|e| e.to_string())?;
        settle(&mut harness);
        println!("{}", json!({"method": method, "reply": replies.try_recv().unwrap_or(json!({"ok": false, "error": "no reply"}))}));
        Ok(())
    };
    for step in steps {
        run_step(step)?;
    }
    if interactive {
        // A driver on the other end of a pipe: one step a line, each answered on stdout before the next is read.
        for line in std::io::stdin().lines() {
            let line = line.map_err(|e| e.to_string())?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str(&line) {
                Ok(step) => run_step(step)?,
                Err(e) => println!("{}", json!({"reply": {"ok": false, "error": format!("not JSON: {e}")}})),
            }
            std::io::stdout().flush().map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    snap(&mut harness, &out)
}

fn main() {
    // Scripted runs never touch the user's preferences or recovery copy, nor each other's.
    let data = data_root();
    loopcraft_engine::autosave::set_data_dir(data.clone());
    let result = run();
    let _ = std::fs::remove_dir_all(data);
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
