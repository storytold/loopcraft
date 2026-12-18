//! The LoopCraft desktop app: the egui frontend in a native window, audio out through the system
//! device, MIDI keyboards in, native file dialogs, and (with `--control <port>`) the JSON control channel that the
//! CLI bridge and MCP server drive.
//!
//! ```text
//! loopcraft [project.loopproj] [--demo [song]] [--control <port>]
//! ```
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use loopcraft_engine::{CHANNEL_STATE_EXTENSION, MIXER_STATE_EXTENSION, PROJECT_EXTENSION, Session};
use loopcraft_ui_egui::{ControlRequest, FileDialog, LoopcraftApp};
use serde_json::{Value, json};

mod audio_in;
mod audio_out;
mod build_channel;
mod build_flavor;
mod launch_profile;
#[cfg(any(test, not(target_os = "freebsd")))]
mod midi_in;
#[cfg(not(target_os = "freebsd"))]
mod midi_out;
mod plugins;
mod profile_root;
mod song_clock;
mod system_settings;

/// Whether LoopCraft draws its own title bar and window buttons: always on Windows, never on macOS
/// (the system's traffic lights and title bar stay). On Linux and the BSDs the suite's shared rule
/// decides (`craft-window`: the desktop's frame where the compositor draws one, LoopCraft's on
/// GNOME's Wayland session); `LOOPCRAFT_TITLEBAR=app` or `=system` overrides it.
fn custom_chrome() -> bool {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        return cfg!(target_os = "windows");
    }
    !craft_window::Choice::probe(craft_window::Prefix::new("LOOPCRAFT")).frame().decorations()
}

fn pick_file(dialog: FileDialog) -> Option<String> {
    let audio = loopcraft_audiofile::EXTENSIONS;
    let picked = match dialog {
        FileDialog::Open => rfd::FileDialog::new().add_filter("LoopCraft project", &[PROJECT_EXTENSION]).pick_file(),
        FileDialog::Save => {
            rfd::FileDialog::new().add_filter("LoopCraft project", &[PROJECT_EXTENSION]).set_file_name(format!("untitled.{PROJECT_EXTENSION}")).save_file()
        }
        FileDialog::ExportWav => rfd::FileDialog::new().add_filter("WAV audio", &["wav"]).set_file_name("song.wav").save_file(),
        FileDialog::ImportAudio => rfd::FileDialog::new().add_filter("Audio", audio).add_filter("SoundFont", &["sf2"]).pick_file(),
        FileDialog::ImportMidi => rfd::FileDialog::new().add_filter("MIDI file", &["mid", "midi"]).pick_file(),
        FileDialog::OpenSoundFont => rfd::FileDialog::new().add_filter("SoundFont", &["sf2"]).pick_file(),
        FileDialog::ExportFolder | FileDialog::PluginFolder => rfd::FileDialog::new().pick_folder(),
        FileDialog::ExportMidi => rfd::FileDialog::new().add_filter("MIDI file", &["mid"]).set_file_name("song.mid").save_file(),
        FileDialog::ExportFlac => rfd::FileDialog::new().add_filter("FLAC audio", &["flac"]).set_file_name("song.flac").save_file(),
        FileDialog::ExportMp3 => rfd::FileDialog::new().add_filter("MP3 audio", &["mp3"]).set_file_name("song.mp3").save_file(),
        FileDialog::ExportOgg => rfd::FileDialog::new().add_filter("Ogg Vorbis audio", &["ogg"]).set_file_name("song.ogg").save_file(),
        FileDialog::ExportZip => rfd::FileDialog::new().add_filter("Zipped loop package", &["zip"]).set_file_name("song.zip").save_file(),
        FileDialog::OpenZip => rfd::FileDialog::new().add_filter("Zipped loop package", &["zip"]).pick_file(),
        FileDialog::SaveMixerState => {
            rfd::FileDialog::new().add_filter("Mixer track state", &[MIXER_STATE_EXTENSION]).set_file_name(format!("track.{MIXER_STATE_EXTENSION}")).save_file()
        }
        FileDialog::OpenMixerState => rfd::FileDialog::new().add_filter("Mixer track state", &[MIXER_STATE_EXTENSION]).pick_file(),
        FileDialog::SaveChannelState => rfd::FileDialog::new()
            .add_filter("Channel state", &[CHANNEL_STATE_EXTENSION])
            .set_file_name(format!("channel.{CHANNEL_STATE_EXTENSION}"))
            .save_file(),
        FileDialog::OpenChannelState => rfd::FileDialog::new().add_filter("Channel state", &[CHANNEL_STATE_EXTENSION]).pick_file(),
    };
    picked.map(|p| p.to_string_lossy().into_owned())
}

/// The longest request the control channel reads, newline included: a line past it ends the
/// connection, so a client cannot fill the app's memory with one that never ends.
const MAX_REQUEST: u64 = 16 << 20;

/// Reads a control connection, and fails with `TimedOut` once `until` has passed, however slowly
/// the bytes come: each read waits only for what is left of the time.
struct Before {
    stream: TcpStream,
    until: Option<Instant>,
}

impl Read for Before {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(until) = self.until {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "no request with the token in time"));
            }
            self.stream.set_read_timeout(Some(left))?;
        }
        self.stream.read(buf)
    }
}

/// How long an error answer may take to go out to a client that does not read it.
const REFUSAL_WRITE: Duration = Duration::from_secs(1);

/// One control connection: JSON lines in, JSON lines out, each request answered by the UI thread.
/// Each request carries the channel's `token`: one without it, or a line that is not JSON (such
/// as an HTTP request a web page sent) or is too long, is answered with an error and ends the
/// connection, and is never carried out. A request with the token and no `method` only opens the
/// connection (the bridge sends one first) and is answered with `null`. Until its first request
/// with the token the connection holds `waiting`, one of the few places for connections not yet
/// known to be the user's, and must send that request before the place's time is up; after it
/// the connection lets go of both. A refused connection gives its place back before it answers.
fn serve_connection(
    stream: TcpStream,
    token: &str,
    limit: u64,
    waiting: Option<Waiting>,
    requests: Sender<ControlRequest>,
    ctx: egui::Context,
) -> std::io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(Before { stream, until: waiting.as_ref().map(|place| place.until) });
    // Declared after the stream, so dropped before it: the place is free by the time the client sees the end.
    let mut place = waiting;
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut reader).take(limit).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        let mut refused = |id: Value, error: String| {
            drop(place.take());
            writer.set_write_timeout(Some(REFUSAL_WRITE))?;
            writeln!(writer, "{}", json!({"id": id, "ok": false, "error": error}))
        };
        if line.last() != Some(&b'\n') && line.len() as u64 == limit {
            return refused(Value::Null, format!("a request is limited to {limit} bytes"));
        }
        let message =
            match std::str::from_utf8(&line).map_err(|e| e.to_string()).and_then(|text| serde_json::from_str::<Value>(text).map_err(|e| e.to_string())) {
                Ok(message) => message,
                Err(e) => return refused(Value::Null, format!("not JSON: {e}")),
            };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        if !message["token"].as_str().is_some_and(|given| loopcraft_engine::control_token::matches(token, given)) {
            return refused(id, "no or wrong \"token\": send the one the app keeps for this port (`loopcraft-cli` does; see docs/agents.md)".into());
        }
        if place.take().is_some() {
            reader.get_mut().until = None;
            writer.set_read_timeout(None)?;
        }
        if message.get("method").is_none() {
            writeln!(writer, "{}", json!({"id": id, "ok": true, "result": null}))?;
            continue;
        }
        let method = message["method"].as_str().unwrap_or_default();
        let params = message.get("params").cloned().unwrap_or(json!({}));
        // Fails fast, with the reason, while the window isn't being drawn.
        let mut reply = loopcraft_ui_egui::ask(&requests, method, params, || ctx.request_repaint());
        reply["id"] = id;
        writeln!(writer, "{reply}")?;
    }
}

/// A new random token for the control channel, in hex.
fn new_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// An open control port: its listener, its token, and the hold on the port (see
/// `loopcraft_engine::control_token::hold`) the app keeps while it listens.
#[derive(Debug)]
struct Control {
    listener: TcpListener,
    token: Arc<str>,
    held: std::fs::File,
}

/// Opens the control port on localhost, with a new token the app keeps for the user (see
/// `loopcraft_engine::control_token`): the control channel can do anything the user can. Only an
/// app that holds the port goes on, so of two starting with the same port only one writes its
/// token; and an app already on the port keeps its own. The token is in its file before the port
/// takes a connection, so a client that reaches the port reads this one. The error says why the
/// channel stays closed.
fn open_control(port: u16) -> Result<Control, String> {
    open_control_keeping(port, |token| loopcraft_engine::control_token::write(port, token).map(drop))
}

/// [`open_control`], with what keeps the token.
fn open_control_keeping(port: u16, keep: impl FnOnce(&str) -> std::io::Result<()>) -> Result<Control, String> {
    let held = loopcraft_engine::control_token::hold(port)
        .map_err(|e| format!("cannot hold port {port}: {e}"))?
        .ok_or_else(|| format!("port {port} is already in use by another LoopCraft"))?;
    if TcpStream::connect_timeout(&(std::net::Ipv4Addr::LOCALHOST, port).into(), Duration::from_millis(500)).is_ok() {
        return Err(format!("port {port} is already in use"));
    }
    let token = new_token().map_err(|e| format!("cannot make its token: {e}"))?;
    keep(&token).map_err(|e| format!("cannot keep its token: {e}"))?;
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("cannot listen on port {port}: {e}"))?;
    Ok(Control { listener, token: token.into(), held })
}

/// How many connections may wait at once for their first request with the token, and how long
/// each may take to send it. A connection past the first is closed at once.
#[derive(Clone, Copy)]
struct Limits {
    waiting: usize,
    first_request: Duration,
}

const LIMITS: Limits = Limits { waiting: 8, first_request: Duration::from_secs(10) };

/// One of the [`Limits::waiting`] places, given back when it is dropped, and when its time is up.
struct Waiting {
    taken: Arc<AtomicUsize>,
    until: Instant,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.taken.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Serves each connection to the control port on a thread of its own.
fn serve_control(control: Control, requests: Sender<ControlRequest>, ctx: egui::Context) {
    let accepting = std::thread::Builder::new().name("control port".into()).spawn(move || {
        let Control { listener, token, held: _held } = control;
        accept_control(&listener, &token, LIMITS, &requests, &ctx, |work| std::thread::Builder::new().name("control connection".into()).spawn(work).map(drop));
    });
    if let Err(e) = accepting {
        log::warn!("the control channel stays closed: cannot start its thread: {e}");
    }
}

/// Takes connections to `listener` for good, each served by `spawn`. One that finds every waiting
/// place taken, or that `spawn` cannot start, is closed, and the next is taken as before.
fn accept_control(
    listener: &TcpListener,
    token: &Arc<str>,
    limits: Limits,
    requests: &Sender<ControlRequest>,
    ctx: &egui::Context,
    spawn: impl Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) {
    let waiting = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(e) => {
                // Such as too many open files: wait a little rather than spin.
                log::debug!("control port: {e}");
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        if waiting.fetch_add(1, Ordering::SeqCst) >= limits.waiting {
            waiting.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let place = Waiting { taken: waiting.clone(), until: Instant::now() + limits.first_request };
        let (token, requests, ctx) = (token.clone(), requests.clone(), ctx.clone());
        let work = Box::new(move || {
            if let Err(e) = serve_connection(stream, &token, MAX_REQUEST, Some(place), requests, ctx) {
                log::debug!("control connection ended: {e}");
            }
        });
        // A thread that cannot start drops its work, which closes the connection and gives back its place.
        if let Err(e) = spawn(work) {
            log::warn!("control connection closed: cannot start its thread: {e}");
        }
    }
}

/// The app icon for the window, taskbar and Dock (assets/app-icon, regenerated by
/// `packaging/icons.sh`). macOS gets the padded variant so it sits on Apple's icon grid in the Dock.
fn app_icon() -> egui::IconData {
    #[cfg(all(target_os = "macos", loopcraft_nightly_v1))]
    let png: &[u8] = include_bytes!("../../../assets/app-icon/loopcraft-nightly-macos-512.png");
    #[cfg(all(target_os = "macos", not(loopcraft_nightly_v1)))]
    let png: &[u8] = include_bytes!("../../../assets/app-icon/loopcraft-macos-512.png");
    #[cfg(all(not(target_os = "macos"), loopcraft_nightly_v1))]
    let png: &[u8] = include_bytes!("../../../assets/app-icon/loopcraft-nightly.png");
    #[cfg(all(not(target_os = "macos"), not(loopcraft_nightly_v1)))]
    let png: &[u8] = include_bytes!("../../../assets/app-icon/hicolor/256x256/apps/ai.storyteller.loopcraft.png");
    eframe::icon_data::from_png_bytes(png).unwrap_or_default()
}

fn main() -> eframe::Result {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // Plain `--version` / `-V` are answered before profile preparation, updates, or any window.
    if build_flavor::version_query(&argv) {
        println!("{}", build_flavor::version_line(build_flavor::COMPILED, build_flavor::STABLE_VERSION_LINE, build_flavor::VERSION));
        return Ok(());
    }
    if build_flavor::COMPILED == build_flavor::BuildFlavor::Stable
        && let Some(result) = loopcraft_ui_egui::updates::finish_helper()
    {
        let failed = result.is_err();
        if let Err(error) = result {
            eprintln!("Update failed: {error}");
        }
        std::process::exit(i32::from(failed));
    }
    let interactive = launch_profile::is_interactive(&argv);
    let launch = match launch_profile::prepare_launch(build_flavor::COMPILED, argv) {
        Ok(launch) => launch,
        Err(error) => {
            eprintln!("LoopCraft launch profile: {error}");
            // The release build has no console on Windows: without a message box it would just vanish.
            // A plugin scan started by the app itself must not wait on a box nobody asked for.
            if interactive {
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("LoopCraft cannot start")
                    .set_description(launch_profile::failure_message(&error))
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
            }
            std::process::exit(1);
        }
    };
    if launch.is_version_query() {
        println!("{}", build_flavor::version_line(build_flavor::COMPILED, build_flavor::STABLE_VERSION_LINE, build_flavor::VERSION));
        return Ok(());
    }
    let nightly = launch.profile.is_nightly();
    if let Some(root) = launch.profile.root() {
        loopcraft_engine::autosave::set_data_dir(root.to_path_buf());
    }
    let (mut project, mut demo, mut control) = (None, None, None);
    let mut args = launch.passthrough_args.iter().map(|a| a.to_string_lossy().into_owned()).peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            // The name of a demo song may follow; First Light without one.
            "--demo" => demo = Some(args.next_if(|name| loopcraft_engine::songs::find(name).is_some())),
            "--control" => control = args.next().and_then(|p| p.parse::<u16>().ok()),
            // Asked by the app itself, to look inside one plugin file where a crash cannot reach it.
            "--scan-plugin" => {
                plugins::answer(&args.next().unwrap_or_default());
                return Ok(());
            }
            "-h" | "--help" => {
                println!("usage: loopcraft [project.{PROJECT_EXTENSION}] [--demo [song]] [--control <port>] [--version]");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("{}", build_flavor::version_line(build_flavor::COMPILED, build_flavor::STABLE_VERSION_LINE, build_flavor::VERSION));
                return Ok(());
            }
            path => project = Some(path.to_string()),
        }
    }
    plugins::install();
    let mut session = Session::default();
    // A person works here: what is opened and saved goes on the list of recent projects.
    session.keep_recent = true;
    // Started on nothing in particular: the last project, for a user who asked for that.
    let project = project.or_else(|| demo.is_none().then(loopcraft_engine::prefs::reopen).flatten());
    // Started on no project at all: the welcome window, unless the user turned it off.
    session.view.welcome = loopcraft_engine::prefs::welcome(project.is_some() || demo.is_some());
    let opened = match project {
        Some(path) => session.execute("file.open", &json!({"path": path})),
        None => match demo {
            Some(name) => session.execute("file.openDemo", &json!({"name": name})),
            // A new project as the preferences say (its tempo).
            None => session.execute("file.new", &json!({})),
        },
    };
    if let Err(e) = opened {
        eprintln!("loopcraft: {e}");
    }
    let control = control.and_then(|port| {
        open_control(port)
            .inspect_err(|e| {
                eprintln!("loopcraft: control channel: {e}");
                // The release build has no console on Windows: the box is where this can be read.
                if interactive {
                    rfd::MessageDialog::new()
                        .set_level(rfd::MessageLevel::Warning)
                        .set_title("LoopCraft control channel")
                        .set_description(format!("The control channel on port {port} stays closed: {e}. LoopCraft opens without it."))
                        .set_buttons(rfd::MessageButtons::Ok)
                        .show();
                }
            })
            .ok()
    });
    // The output opens with the first frame, from the saved audio settings; the input when a take starts.
    let input = Arc::new(Mutex::new(String::new()));
    let clock = Arc::new(song_clock::SongClock::default());
    let audio = audio_out::AudioHost::new(session.renderer.clone(), input.clone()).with_clock(clock.clone());

    let chrome = custom_chrome();
    let app_title = if nightly { "LoopCraft Nightly" } else { "LoopCraft" };
    let app_id = if nightly { build_flavor::NIGHTLY_APP_ID } else { build_flavor::APP_ID };
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(app_title)
            // Wayland and X11 match the window to the desktop entry by this id.
            .with_app_id(app_id)
            .with_icon(app_icon())
            .with_inner_size([1920.0, 1080.0])
            .with_min_inner_size([1024.0, 600.0])
            .with_decorations(!chrome),
        ..Default::default()
    };
    if let Some(root) = launch.profile.root() {
        options.persistence_path = Some(root.join("egui-state"));
    }
    eframe::run_native(
        app_title,
        options,
        Box::new(move |cc| {
            let wake_in = cc.egui_ctx.clone();
            let wake_out = cc.egui_ctx.clone();
            let display = raw_window_handle::HasDisplayHandle::display_handle(cc).ok().map(|handle| handle.as_raw());
            let mut app = LoopcraftApp::new(session)
                .with_file_picker(Box::new(pick_file))
                .with_audio_recorder(Box::new(audio_in::CpalIn::new(input).with_clock(clock).with_waker(move || wake_in.request_repaint())))
                .with_audio_settings(Box::new(audio.with_waker(move || wake_out.request_repaint())))
                .with_system_settings(Box::new(system_settings::SystemSettings::new(cc.egui_ctx.clone(), display)))
                .with_context(&cc.egui_ctx)
                .with_plugin_host(Box::new(plugins::Plugins))
                .with_recovery();
            if !nightly {
                app.show_update_outcome_on_start();
            }
            plugins::start(&cc.egui_ctx);
            // Plugin editors belong to the app's window, and stay in front of it.
            #[cfg(windows)]
            if let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(cc)
                && let raw_window_handle::RawWindowHandle::Win32(window) = handle.as_raw()
            {
                loopcraft_plugins::set_owner(window.hwnd.get() as *mut std::ffi::c_void);
            }
            // On X11 too; under Wayland the editors' X11 windows have no owner to name.
            #[cfg(all(unix, not(target_os = "macos")))]
            if let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(cc) {
                match handle.as_raw() {
                    raw_window_handle::RawWindowHandle::Xlib(window) => loopcraft_plugins::set_owner(window.window as usize as *mut std::ffi::c_void),
                    raw_window_handle::RawWindowHandle::Xcb(window) => loopcraft_plugins::set_owner(window.window.get() as usize as *mut std::ffi::c_void),
                    _ => {}
                }
            }
            #[cfg(not(target_os = "freebsd"))]
            {
                app = app.with_midi_input(Box::new(midi_in::MidirIn::new(cc.egui_ctx.clone()))).with_midi_output(Box::new(midi_out::MidirOut::default()));
            }
            if chrome {
                app = app.with_custom_chrome();
            }
            if let Some(control) = control {
                let (tx, rx) = mpsc::channel();
                serve_control(control, tx, cc.egui_ctx.clone());
                app = app.with_control(rx);
            }
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod control_tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::serve_connection;

    /// A connection to a control channel that keeps `token` and reads lines up to `limit`; the
    /// requests that get through arrive on the receiver.
    fn channel(token: &'static str, limit: u64) -> (TcpStream, mpsc::Receiver<loopcraft_ui_egui::ControlRequest>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let (requests, received) = mpsc::channel();
        std::thread::spawn(move || serve_connection(stream, token, limit, None, requests, egui::Context::default()));
        (client, received)
    }

    /// Sends `line` and reads the reply, and whether the app closed the connection after it.
    fn send(client: &mut TcpStream, line: &[u8]) -> (Value, bool) {
        client.write_all(line).unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut reply = String::new();
        reader.read_line(&mut reply).unwrap();
        let mut rest = String::new();
        let closed = reader.read_line(&mut rest).is_ok_and(|n| n == 0);
        (serde_json::from_str(&reply).unwrap(), closed)
    }

    #[test]
    fn a_request_without_the_token_is_refused_and_ends_the_connection() {
        // As much as the limit with no newline in it: a line that goes on past what the app reads.
        let long = format!("{{\"id\": 1, \"method\": \"ui.text\", \"token\": \"secret\", \"params\": {{\"text\": \"{}", "x".repeat(64));
        let refused: [&[u8]; 6] = [
            b"{\"id\": 1, \"method\": \"file.save\", \"params\": {\"path\": \"/tmp/x\"}}\n",
            b"  \t\n",
            b"{\"id\": 1, \"method\": \"file.save\", \"token\": \"wrong\"}\n",
            b"{\"id\": 1, \"method\": \"file.save\", \"token\": 7}\n",
            b"POST / HTTP/1.1\n",
            &long.as_bytes()[..64],
        ];
        for line in refused {
            let (mut client, received) = channel("secret", 64);
            let (reply, closed) = send(&mut client, line);
            assert!(reply["ok"] == false && closed, "{reply} for {}", String::from_utf8_lossy(line));
            assert!(received.try_recv().is_err(), "carried out: {}", String::from_utf8_lossy(line));
        }
    }

    /// A port nothing listens on.
    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    #[test]
    fn a_client_that_reaches_the_port_reads_the_token_it_asks_for() {
        loopcraft_engine::scope::isolate();
        // A restart, with the token of an earlier run in the file, and a first start, with none.
        for earlier in [Some("an earlier run's"), None] {
            let port = free_port();
            let file = loopcraft_engine::control_token::path(port).unwrap();
            if let Some(token) = earlier {
                loopcraft_engine::control_token::write(port, token).unwrap();
            }
            // Reads the file the moment the port answers, as the bridge does.
            let client = std::thread::spawn(move || {
                let until = std::time::Instant::now() + Duration::from_secs(10);
                while std::time::Instant::now() < until {
                    if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                        return std::fs::read_to_string(&file).ok();
                    }
                }
                None
            });
            let control = super::open_control(port).unwrap();
            assert_eq!(client.join().unwrap().as_deref(), Some(&*control.token), "after {earlier:?}");
        }
    }

    #[test]
    fn the_token_is_kept_before_the_port_takes_a_connection() {
        loopcraft_engine::scope::isolate();
        let port = free_port();
        let mut listening = None;
        let control = super::open_control_keeping(port, |_| {
            listening = Some(TcpStream::connect(("127.0.0.1", port)).is_ok());
            Ok(())
        })
        .unwrap();
        assert_eq!((listening, control.token.len()), (Some(false), 64));
        assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());
    }

    #[test]
    fn an_app_already_on_the_port_keeps_its_token() {
        loopcraft_engine::scope::isolate();
        let theirs = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = theirs.local_addr().unwrap().port();
        loopcraft_engine::control_token::write(port, "theirs").unwrap();
        let error = super::open_control(port).unwrap_err();
        assert!(error.contains("already in use"), "{error}");
        assert_eq!(loopcraft_engine::control_token::read(port).unwrap(), "theirs");
    }

    /// Sends one request with `token` and answers it from the app's side, as the bridge and the UI do.
    fn carried_out(port: u16, token: &str, received: &mpsc::Receiver<loopcraft_ui_egui::ControlRequest>) -> Value {
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(client, "{}", json!({"id": 1, "method": "engine.inspect", "token": token})).unwrap();
        received.recv_timeout(Duration::from_secs(10)).unwrap().reply.send(json!({"ok": true, "result": 7})).unwrap();
        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    #[test]
    fn of_two_apps_starting_on_one_port_the_one_that_listens_keeps_its_token() {
        loopcraft_engine::scope::isolate();
        let port = free_port();
        // The second app starts while the first is between keeping its token and listening.
        let mut second = None;
        let first = super::open_control_keeping(port, |token| {
            loopcraft_engine::control_token::write(port, token)?;
            second = Some(super::open_control(port).map(drop));
            Ok(())
        })
        .unwrap();
        let second = second.unwrap().unwrap_err();
        assert!(second.contains("already in use by another LoopCraft"), "{second}");
        // And a third once it listens.
        assert!(super::open_control(port).is_err());
        // A fresh client reads the first app's token, and the first app carries its request out.
        assert_eq!(loopcraft_engine::control_token::read(port).unwrap(), *first.token);
        let (requests, received) = mpsc::channel();
        super::serve_control(first, requests, egui::Context::default());
        let token = loopcraft_engine::control_token::read(port).unwrap();
        assert_eq!(carried_out(port, &token, &received), json!({"id": 1, "ok": true, "result": 7}));
    }

    #[test]
    fn a_full_or_failing_control_port_still_serves_a_later_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (requests, received) = mpsc::channel();
        let limits = super::Limits { waiting: 1, first_request: Duration::from_millis(300) };
        // The thread the port asks for while this is set cannot be started.
        let no_threads = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let failing = no_threads.clone();
        std::thread::spawn(move || {
            let token: std::sync::Arc<str> = "secret".into();
            super::accept_control(&listener, &token, limits, &requests, &egui::Context::default(), |work| {
                if failing.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    return Err(std::io::Error::other("no more threads"));
                }
                std::thread::spawn(work);
                Ok(())
            });
        });
        let closed = |client: &mut TcpStream| {
            client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut rest = Vec::new();
            std::io::Read::read_to_end(client, &mut rest).is_ok_and(|_| rest.is_empty())
        };
        // A connection that sends nothing takes the only waiting place; the next is closed at once.
        let mut idle = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut turned_away = TcpStream::connect(("127.0.0.1", port)).unwrap();
        assert!(closed(&mut turned_away));
        // At once, not when its time is up: the idle one, which came first, is still open.
        idle.set_nonblocking(true).unwrap();
        assert_eq!(idle.peek(&mut [0]).map_err(|e| e.kind()), Err(std::io::ErrorKind::WouldBlock));
        idle.set_nonblocking(false).unwrap();
        // The idle one is closed when its time is up, which gives the place back.
        let started = std::time::Instant::now();
        assert!(closed(&mut idle) && started.elapsed() < Duration::from_secs(5));
        // One whose thread cannot start is closed, and the port takes the next. (Each place is
        // given back as its connection's work is dropped, just after the client sees it end.)
        std::thread::sleep(Duration::from_millis(200));
        no_threads.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut no_thread = TcpStream::connect(("127.0.0.1", port)).unwrap();
        assert!(closed(&mut no_thread));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(carried_out(port, "secret", &received), json!({"id": 1, "ok": true, "result": 7}));
    }

    #[test]
    fn a_connection_that_sent_the_token_is_not_timed_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (requests, received) = mpsc::channel();
        let limits = super::Limits { waiting: 1, first_request: Duration::from_millis(200) };
        std::thread::spawn(move || {
            let token: std::sync::Arc<str> = "secret".into();
            super::accept_control(&listener, &token, limits, &requests, &egui::Context::default(), |work| {
                std::thread::spawn(work);
                Ok(())
            });
        });
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        for _ in 0..2 {
            writeln!(client, "{}", json!({"id": 1, "method": "engine.inspect", "token": "secret"})).unwrap();
            received.recv_timeout(Duration::from_secs(10)).unwrap().reply.send(json!({"ok": true, "result": 7})).unwrap();
            let mut reply = String::new();
            reader.read_line(&mut reply).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&reply).unwrap()["ok"], true);
            // Longer than a connection may wait for its first request: this one has sent it.
            std::thread::sleep(Duration::from_millis(500));
        }
        // And it no longer holds the waiting place.
        assert_eq!(carried_out(port, "secret", &received)["ok"], true);
    }

    /// Takes connections to a new port as the app does, with `limits`; the requests that get through
    /// arrive on the receiver.
    fn port_with(limits: super::Limits) -> (u16, mpsc::Receiver<loopcraft_ui_egui::ControlRequest>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (requests, received) = mpsc::channel();
        std::thread::spawn(move || {
            let token: std::sync::Arc<str> = "secret".into();
            super::accept_control(&listener, &token, limits, &requests, &egui::Context::default(), |work| {
                std::thread::spawn(work);
                Ok(())
            });
        });
        (port, received)
    }

    #[test]
    fn a_slow_or_refused_connection_gives_its_place_back_in_time() {
        let (port, received) = port_with(super::Limits { waiting: 1, first_request: Duration::from_millis(300) });
        // A byte every 50 ms and never a whole line: the time is up for the request as a whole.
        let mut slow = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut dribble = slow.try_clone().unwrap();
        std::thread::spawn(move || {
            while dribble.write_all(b"{").is_ok() {
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let started = std::time::Instant::now();
        slow.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let _ = std::io::Read::read_to_end(&mut slow, &mut Vec::new());
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        std::thread::sleep(Duration::from_millis(100));
        // A refused client that never reads an answer too long for the socket's buffers.
        let mut deaf = TcpStream::connect(("127.0.0.1", port)).unwrap();
        writeln!(deaf, "{}", json!({"id": "x".repeat(8 << 20), "method": "engine.inspect", "token": "wrong"})).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(carried_out(port, "secret", &received)["ok"], true);
        drop(deaf);
    }

    #[test]
    fn a_bridged_mcp_session_idle_past_the_first_request_time_still_reaches_the_app() {
        loopcraft_engine::scope::isolate();
        let (port, received) = port_with(super::Limits { waiting: 1, first_request: Duration::from_millis(200) });
        loopcraft_engine::control_token::write(port, "secret").unwrap();
        let mut bridge = loopcraft_automation::Bridge::connect(port).unwrap();
        // Answered by the MCP server itself, without the app.
        for method in ["initialize", "tools/list"] {
            let reply = loopcraft_automation::handle_message(&mut bridge, &json!({"jsonrpc": "2.0", "id": 1, "method": method})).unwrap();
            assert!(reply.get("result").is_some(), "{reply}");
        }
        std::thread::sleep(Duration::from_millis(500));
        let app = std::thread::spawn(move || received.recv_timeout(Duration::from_secs(10)).unwrap().reply.send(json!({"ok": true, "result": 7})).unwrap());
        let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "inspect"}});
        let reply = loopcraft_automation::handle_message(&mut bridge, &call).unwrap();
        app.join().unwrap();
        assert_eq!(reply["result"]["isError"], false, "{reply}");
    }

    #[test]
    fn a_request_with_the_token_is_carried_out() {
        let (mut client, received) = channel("secret", 64);
        let answer = std::thread::spawn(move || {
            let request = received.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!((request.method.as_str(), &request.params), ("engine.inspect", &json!({})));
            request.reply.send(json!({"ok": true, "result": 7})).unwrap();
        });
        client.write_all(b"{\"id\": 3, \"method\": \"engine.inspect\", \"token\": \"secret\"}\n").unwrap();
        let mut reply = String::new();
        BufReader::new(client.try_clone().unwrap()).read_line(&mut reply).unwrap();
        answer.join().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&reply).unwrap(), json!({"id": 3, "ok": true, "result": 7}));
    }
}
