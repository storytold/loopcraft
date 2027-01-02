//! File dialogs, prompts, confirmation, recovery, exit and the update outcome.
//!
//! The dialogs live on the app's `DialogHost` (`app.dialogs`); what an answer goes on to run is held
//! in [`Pending`]. [`show`] runs once per root pass: the update flow, the dialogs, then the answers
//! they gave, the file pick to send and the pick answered. Each result is taken once from the host and
//! each pick answer once from the file service, so a second pass in the same frame applies nothing again.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use craft::host::{PickRequest, Picked};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::dialog::{
    CloseAnswer, CloseScope, DialogId, DialogResult, DialogStack, HostedUnsavedChangesDialog, PromptChoice, RecoveredDocument, RecoveryAnswer, RecoveryDialog,
    StackDialog, StandardPrompt, UnsavedChangesDialog, dialog_id,
};
use craft::ui::patterns::form_dialogs::{AboutColumn, AboutInfo, AboutLayout, AboutLink, AboutPages, Credits, FormDialog, HostedAbout};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::runtime::windows::{WindowAction, WindowHost};
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::shell::embed::CloseDecision;
use craft::ui::text::TextField;
use craft_mcp::roots::Roots;
use egui::{Context, Ui};
use loopcraft_engine::bounce::template_file_taken;
use loopcraft_engine::{CHANNEL_STATE_EXTENSION, LINKS, MIXER_STATE_EXTENSION, PROJECT_EXTENSION, PendingEdits};
use serde_json::{Value, json};

use crate::{LoopcraftApp, export};

/// The file dialogs the app opens, one per kind of file it reads or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDialog {
    /// A project to open.
    Open,
    /// The project's file to save to.
    Save,
    /// A WAV file to render to.
    ExportWav,
    /// An audio file or a SoundFont to bring in.
    ImportAudio,
    /// A MIDI file to import.
    ImportMidi,
    /// A SoundFont for an open MIDI import.
    OpenSoundFont,
    /// A MIDI file to write.
    ExportMidi,
    /// A folder to write several files into.
    ExportFolder,
    /// A FLAC file to render to.
    ExportFlac,
    /// An MP3 file to render to.
    ExportMp3,
    /// An Ogg Vorbis file to render to.
    ExportOgg,
    /// A folder to look for installed plugins in.
    PluginFolder,
    /// A zipped loop package to write.
    ExportZip,
    /// A zipped loop package to open.
    OpenZip,
    /// A mixer track state (`.loopmix`) to write, and one to read.
    SaveMixerState,
    /// A mixer track state to read.
    OpenMixerState,
    /// A channel state (`.loopchan`) to write, and one to read.
    SaveChannelState,
    /// A channel state to read.
    OpenChannelState,
}

impl FileDialog {
    /// The dialog for the state file `command` reads or writes, when a menu runs it: a
    /// programmatic call names its path.
    pub(crate) fn of_state(command: &str) -> Option<FileDialog> {
        Some(match command {
            "mixer.saveState" => FileDialog::SaveMixerState,
            "mixer.loadState" => FileDialog::OpenMixerState,
            "channel.saveState" => FileDialog::SaveChannelState,
            "channel.loadState" => FileDialog::OpenChannelState,
            _ => return None,
        })
    }

    /// The host pick request for this dialog: its filters and file names. Project files share the
    /// `document` folder memory and renders the `export` one; every other kind remembers its own.
    pub(crate) fn request(self) -> PickRequest {
        let save = |purpose: &str, kind: &str, extension: &str, name: String| PickRequest::save(purpose).filter(kind, &[extension]).file_name(name);
        let open = |purpose: &str, kind: &str, extensions: &[&str]| PickRequest::open(purpose).filter(kind, extensions);
        match self {
            FileDialog::Open => open("document", "LoopCraft project or package", &[PROJECT_EXTENSION, "zip"]),
            FileDialog::Save => save("document", "LoopCraft project", PROJECT_EXTENSION, format!("untitled.{PROJECT_EXTENSION}")),
            FileDialog::ExportWav => save("export", "WAV audio", "wav", "song.wav".into()),
            FileDialog::ImportAudio => open("audio", "Audio", loopcraft_audiofile::EXTENSIONS).filter("SoundFont", &["sf2"]),
            FileDialog::OpenSoundFont => open("soundfont", "SoundFont", &["sf2"]),
            FileDialog::ImportMidi => open("midi", "MIDI file", &["mid", "midi"]),
            FileDialog::ExportMidi => save("export", "MIDI file", "mid", "song.mid".into()),
            FileDialog::ExportFolder => PickRequest::folder("export"),
            FileDialog::ExportFlac => save("export", "FLAC audio", "flac", "song.flac".into()),
            FileDialog::ExportMp3 => save("export", "MP3 audio", "mp3", "song.mp3".into()),
            FileDialog::ExportOgg => save("export", "Ogg Vorbis audio", "ogg", "song.ogg".into()),
            FileDialog::PluginFolder => PickRequest::folder("plugins"),
            FileDialog::ExportZip => save("export", "Zipped loop package", "zip", "song.zip".into()),
            FileDialog::OpenZip => open("package", "Zipped loop package", &["zip"]),
            FileDialog::SaveMixerState => save("mixerState", "Mixer track state", MIXER_STATE_EXTENSION, format!("track.{MIXER_STATE_EXTENSION}")),
            FileDialog::OpenMixerState => open("mixerState", "Mixer track state", &[MIXER_STATE_EXTENSION]),
            FileDialog::SaveChannelState => save("channelState", "Channel state", CHANNEL_STATE_EXTENSION, format!("channel.{CHANNEL_STATE_EXTENSION}")),
            FileDialog::OpenChannelState => open("channelState", "Channel state", &[CHANNEL_STATE_EXTENSION]),
        }
    }

    /// Why this chooser cannot run in the browser yet, if unsupported.
    pub(crate) fn browser_unsupported_reason(self) -> Option<&'static str> {
        match self {
            FileDialog::Open
            | FileDialog::ImportAudio
            | FileDialog::OpenSoundFont
            | FileDialog::ImportMidi
            | FileDialog::OpenZip
            | FileDialog::OpenMixerState
            | FileDialog::OpenChannelState => None,
            FileDialog::Save
            | FileDialog::ExportWav
            | FileDialog::ExportFlac
            | FileDialog::ExportMp3
            | FileDialog::ExportOgg
            | FileDialog::ExportMidi
            | FileDialog::ExportZip
            | FileDialog::SaveMixerState
            | FileDialog::SaveChannelState => Some("Saving and exporting files is not supported in the browser yet"),
            FileDialog::ExportFolder | FileDialog::PluginFolder => Some("Folder selection is not supported in the browser"),
        }
    }
}

/// What an answered pick runs: a command with the path in its parameters, the same for a folder, or
/// the export that waits for its path.
pub(crate) enum Then {
    /// Sets `params["path"]` and runs the command again through `invoke_with`, so the dirty guard
    /// and the commands that ask more (`file.importMidi`) run as for a path given at once. The
    /// work is what the user let go or saved before the pick, if that was asked: it is not
    /// asked about twice, and any other is.
    Run(&'static str, Value, Option<Work>),
    /// Sets the named field of the parameters (a command that names its file otherwise than
    /// `path`: `mixer.effect`'s `sample`) to the picked file and runs the command.
    Set(&'static str, Value, &'static str),
    /// Sets `params["path"]` to the folder and runs the command.
    Folder(&'static str, Value),
    /// Finishes an export with the picked path.
    Export(export::Pending),
    /// The MIDI import options in effect when the chooser opened.
    SoundFont(Value),
}

/// What waits for an answer, a pick or renders, and the grants in force when it was asked for: it
/// can run long after the input that asked is done with.
pub(crate) struct Waiting<T = (String, Value)> {
    pub(crate) then: T,
    grants: Option<Roots>,
}

impl<T> Waiting<T> {
    pub(crate) fn new(app: &LoopcraftApp, then: T) -> Self {
        Waiting { then, grants: app.session.grants().cloned() }
    }

    /// What was asked for under `grants`, by a command that left it to the app.
    pub(crate) fn asked_under(grants: Option<Roots>, then: T) -> Self {
        Waiting { then, grants }
    }

    /// Runs it with `run`, held as it was asked for.
    pub(crate) fn run(self, app: &mut LoopcraftApp, run: impl FnOnce(&mut LoopcraftApp, T)) {
        let in_force = app.session.grants().cloned();
        app.session.hold_to(self.grants);
        run(app, self.then);
        app.session.hold_to(in_force);
    }

    /// It is answered now: where the user asked, it is held as that answer is. What an agent asked for
    /// is not for another one, with other grants, to answer: it is let go.
    fn answered(self, app: &mut LoopcraftApp) -> Option<Self> {
        let answering = app.session.grants().cloned();
        if self.grants.is_some() && answering.is_some() && self.grants != answering {
            app.status = "Another agent, with other file grants, asked for this: nothing was done".into();
            return None;
        }
        Some(Waiting { grants: self.grants.or(answering), ..self })
    }
}

/// The work there was at one moment ([`LoopcraftApp::work`]): equal as long as nothing was done since.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Work {
    pub(crate) revision: u64,
    pub(crate) edits: Option<PendingEdits>,
}

/// A project or package dropped or picked as bytes, kept while an unsaved-changes or render-job
/// prompt waits for an answer.
struct StagedOpen {
    zip_only: bool,
    name: String,
    bytes: Vec<u8>,
}

/// What the open dialogs go on to run, and the chosen exit. The dialogs themselves are on
/// `app.dialogs`; one of each kind is open at a time, so each holds one continuation.
#[derive(Default)]
pub(crate) struct Pending {
    /// The command (with its parameters) that unsaved work stands in the way of.
    unsaved: Option<Waiting>,
    /// The work that question is about.
    asked_at: Work,
    /// The last one plugins alone changed since the user let the rest go.
    pub(crate) plugins_asked_at: Option<Work>,
    /// The command that waits for Save to leave the project clean: a save that asks for its path
    /// finishes in a later pass.
    after_save: Option<Waiting>,
    /// The command that closes the project renders still run for.
    jobs: Option<Waiting>,
    /// Counter for ID-bound staged byte opens so concurrent prompts cannot cross-wire continuations.
    next_staged_id: u64,
    /// Bytes waiting behind an unsaved-changes or render-job prompt, keyed by staged open ID.
    staged_opens: std::collections::BTreeMap<u64, StagedOpen>,
    /// The save (`preset.save` or `file.saveAsTemplate`) and its parameters while the user is asked
    /// whether to replace their preset or template of that name, with the project open then and,
    /// for a template, the file asked about, extension and all.
    replace: Option<Waiting<(&'static str, Value, std::sync::Arc<loopcraft_project::Project>, Option<String>)>>,
    /// The command the open prompt runs with the typed `name`.
    prompt: Option<Waiting<(&'static str, Value)>>,
    /// The pick asked for since the last pass, sent through the frame's host by [`show`].
    ask: Option<(FileDialog, Waiting<Then>)>,
    /// The user already answered the unsaved-changes question for the next command.
    confirmed: bool,
    /// File ▸ Exit ran: the window closes at the end of this root pass.
    exit: bool,
    /// The close the app sent itself, which the close guard lets through.
    pub(crate) leaving: bool,
    /// The unsaved work the user let go by that exit (`work_let_go`).
    let_go: Option<Work>,
}

/// An import behind a question must still be the one shown in its dialog.
pub(crate) fn check_midi_import(app: &mut LoopcraftApp, shown: Option<&Value>) {
    let stale = |waiting: &Waiting| waiting.then.0 == "file.importMidi" && Some(&waiting.then.1) != shown;
    let mut close = false;
    for pending in [&mut app.pending.jobs, &mut app.pending.unsaved] {
        if pending.take_if(|p| stale(p)).is_some() {
            close = true;
        }
    }
    if close && let Some(question) = app.dialogs.open_dialogs().into_iter().find(|d| d.key.as_deref() == Some("confirm")) {
        app.dialogs.close_by_id(question.id);
    }
    app.pending.after_save.take_if(|p| stale(p));
    app.jobs.after.take_if(|p| stale(p));
}

impl Pending {
    /// Whether the user let unsaved work go for the command now running; read once.
    pub(crate) fn take_confirmed(&mut self) -> bool {
        std::mem::take(&mut self.confirmed)
    }

    /// File ▸ Exit ran: the window closes at the end of the pass. `let_go`: the work the user
    /// answered Don't Save for, if that was asked.
    pub(crate) fn request_exit(&mut self, let_go: Option<Work>) {
        (self.exit, self.let_go) = (true, let_go);
    }

    /// Asks for a file for `dialog`; the next root pass sends the request, and a pick asked for
    /// before then replaces this one.
    pub(crate) fn ask_file(&mut self, dialog: FileDialog, then: Waiting<Then>) {
        self.ask = Some((dialog, then));
    }

    fn stage_open(&mut self, staged: StagedOpen) -> u64 {
        self.next_staged_id = self.next_staged_id.wrapping_add(1);
        let id = self.next_staged_id;
        self.staged_opens.insert(id, staged);
        id
    }

    fn discard_staged_if_matching(&mut self, params: &Value) {
        if let Some(id) = params.get("_staged").and_then(Value::as_u64) {
            self.staged_opens.remove(&id);
        }
    }
}

/// Answers a continuation, discarding any staged open bytes it held when another agent's grants
/// reject it.
fn answer_staged(app: &mut LoopcraftApp, waiting: Waiting) -> Option<Waiting> {
    let staged = waiting.then.1.get("_staged").and_then(Value::as_u64);
    let answered = waiting.answered(app);
    if answered.is_none()
        && let Some(id) = staged
    {
        app.pending.staged_opens.remove(&id);
    }
    answered
}

/// Opens the question `dialog`. The one of its kind that it replaces is cancelled, which is no answer
/// to this one.
fn open_question<D: StackDialog>(app: &mut LoopcraftApp, dialog: D) {
    app.dialogs.open(dialog);
    let _replaced = app.dialogs.take::<D>();
}

/// Opens the one-line prompt; OK runs `command` with `params` plus the typed `name`.
pub(crate) fn ask(app: &mut LoopcraftApp, title: &str, text: &str, command: &'static str, params: Value) {
    // The same question twice (a node's double click is two activations, each of which asks) is one prompt: the
    // second would replace the first's typed text.
    let same = |asked: &Waiting<_>| asked.then == (command, params.clone()) && asked.grants.as_ref() == app.session.grants();
    if app.pending.prompt.as_ref().is_some_and(same) && app.dialogs.get_mut::<AskDialog>().is_some() {
        return;
    }
    open_question(app, AskDialog { title: title.to_owned(), text: text.to_owned(), select: true });
    app.pending.prompt = Some(Waiting::new(app, (command, params)));
}

/// Asks about the renders still running before `id` closes their project.
pub(crate) fn ask_jobs(app: &mut LoopcraftApp, id: &str, params: Value) {
    if let Some(old) = app.pending.jobs.as_ref().map(|w| &w.then.1).cloned() {
        app.pending.discard_staged_if_matching(&old);
    }
    let prompt = StandardPrompt::custom("A render is still running in the background.")
        .title("Still rendering")
        .button(PromptChoice::Proceed, "Wait")
        .button(PromptChoice::Alternate, "Cancel job")
        .button(PromptChoice::Cancel, "Keep working")
        .automation_key("confirm")
        .answer_key(PromptChoice::Proceed, "wait")
        .answer_key(PromptChoice::Alternate, "canceljob")
        .answer_key(PromptChoice::Cancel, "keepworking");
    open_question(app, prompt);
    (app.pending.jobs, app.pending.replace) = (Some(Waiting::new(app, (id.to_owned(), params))), None);
}

/// Asks about unsaved work before `id` throws it away: Save, Don't Save or Cancel.
pub(crate) fn ask_unsaved(app: &mut LoopcraftApp, id: &str, params: Value) {
    if let Some(old) = app.pending.unsaved.as_ref().map(|w| &w.then.1).cloned() {
        app.pending.discard_staged_if_matching(&old);
    }
    let scope = if id == "file.exit" { CloseScope::Quit } else { CloseScope::Close };
    let name = project_name(app);
    let question = UnsavedChangesDialog::new(scope, name).message("This project has changes that are not saved.").automation_key("confirm");
    open_question(app, HostedUnsavedChangesDialog::new(question));
    (app.pending.unsaved, app.pending.asked_at) = (Some(Waiting::new(app, (id.to_owned(), params))), app.work());
}

/// Offers the work left behind by a session that crashed or was closed without asking.
pub(crate) fn offer_recovery(app: &mut LoopcraftApp) {
    let Some((project, age)) = app.session.offer_recovery() else { return };
    let name = if project.title.trim().is_empty() { "Untitled project".to_owned() } else { project.title.clone() };
    let document = RecoveredDocument::new("recovery", name, age).note("LoopCraft closed last time with work that was not saved. That work has been kept.");
    app.dialogs.open(RecoveryDialog::new(document));
}

/// Keeps the recovery copy fresh while there is unsaved work.
pub(crate) fn autosave(app: &mut LoopcraftApp, ctx: &Context) {
    let every = app.settings.autosave_secs;
    let now = ctx.input(|i| i.time);
    // Not in the frame between the answer and the close: `settle_recovery` sees to the copy then.
    if now - app.last_autosave >= every && !app.pending.leaving {
        app.last_autosave = now;
        if let Err(e) = app.session.autosave() {
            app.status = e.to_string();
        }
    }
    if app.session.dirty {
        ctx.request_repaint_after(Duration::from_secs_f64(every));
    }
}

/// Whether the user agreed to leave with the project as it is now. A quit by macOS (⌘Q, the Dock,
/// logging out) reaches `on_exit` without asking.
fn work_let_go(app: &LoopcraftApp) -> bool {
    app.pending.let_go == Some(app.work())
}

/// Ends a running take at exit, and says on the terminal what the hint bar can't any more: why it
/// could not be kept in full, and where it is.
pub(crate) fn end_last_take(app: &mut LoopcraftApp) {
    let taking = app.take.is_some();
    app.end_take();
    if taking && !app.status.is_empty() {
        tell_terminal(&app.status);
    }
}

/// The recovery copy at exit: kept for the next start, with the last changes to the project, while
/// there is unsaved work the user did not let go, else removed.
pub(crate) fn settle_recovery(app: &mut LoopcraftApp) {
    // First all that is not in the project yet, so that what came after the answer shows. After an
    // answer, what goes on by itself is no work to keep: the end of a take with nothing played that
    // waits for it, and a plugin that changes without the user.
    let asked = work_let_go(app);
    let plugins_move = app.transport.playing || app.pending.plugins_asked_at.is_some();
    app.finish_work_under_way();
    if !asked {
        app.end_note_take();
    }
    let unkept = if asked && plugins_move { Vec::new() } else { app.session.take_in_plugin_edits() };
    if work_let_go(app) || !app.has_unsaved_work() {
        app.session.clear_autosave();
    } else {
        keep_unsaved_work(app);
    }
    if !work_let_go(app) {
        unkept.iter().for_each(|warning| tell_terminal(warning));
    }
}

/// Writes the recovery copy, with the audio editor's edits applied: the editor goes with the window.
fn keep_unsaved_work(app: &mut LoopcraftApp) {
    let edits = if app.session.editor_pending() { app.session.keep_editor_edits() } else { Ok(()) };
    // Without a new copy, an earlier timed one stays.
    let copy = app.session.autosave().map(|_| ());
    for e in [edits, copy].into_iter().filter_map(Result::err) {
        tell_terminal(&format!("the unsaved work could not be kept in full: {e}"));
    }
}

/// Says `message` on the terminal, now that the window is gone. One that takes nothing (a closed
/// pipe) must not end the exit, as it would with `eprintln!`.
fn tell_terminal(message: &str) {
    let _ = writeln!(std::io::stderr().lock(), "loopcraft: {message}");
}

/// Runs once per root pass: the update flow, the dialogs, then their answers and the
/// continuations, the pick to send and the pick answered, and last the chosen exit.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.updates.tick(ui.ctx());
        let can_start = !app.has_unsaved_work() && !app.session.jobs.busy() && !app.transport.playing;
        match app.updates.run(&mut app.dialogs, can_start) {
            craft::update::updater::Action::Close => close_window(app, ui.ctx()),
            craft::update::updater::Action::OpenUrl(url) => request_open(ui.ctx(), OpenRequest::url(url, true)),
            _ => {}
        }
    }
    sync_about(app);
    app.dialogs.run(ui);
    answers(app, ui);
    send_pick(app, ui);
    answer_pick(app, ui);
    if std::mem::take(&mut app.pending.exit) {
        close_window(app, ui.ctx());
    }
}

/// Whether the window may close now, or the exit waits on a question. While an update replaces
/// the app's files the window stays. A close the app sent itself goes through. Unsaved work, an audio
/// take in progress among it, or a render still running goes through File ▸ Exit, whose guard asks
/// about it and closes once answered.
pub(crate) fn close_requested(app: &mut LoopcraftApp) -> CloseDecision {
    #[cfg(not(target_arch = "wasm32"))]
    if app.updates.is_installing() {
        return CloseDecision::Hold;
    }
    if std::mem::take(&mut app.pending.leaving) {
        return CloseDecision::Close;
    }
    if !app.session.jobs.busy() {
        app.take_in_work();
    }
    if app.has_unsaved_work() || app.session.jobs.busy() {
        app.invoke("file.exit");
        return CloseDecision::Hold;
    }
    CloseDecision::Close
}

/// Opens the OS files the shell reports: a zip through `file.openZip`, any other through
/// `payload::open_file`, which does what the browser does with it (a project opens, a MIDI file is
/// imported, a SoundFont gets its player, audio a sampler). On platforms without filesystem paths
/// (the web), dropped bytes are loaded directly into the session.
pub(crate) fn dropped_files(app: &mut LoopcraftApp, files: Vec<craft::ui::contract::OsFile>) {
    for file in files {
        if let Some(path) = file.path {
            let text = path.to_string_lossy().into_owned();
            if text.is_empty() {
                continue;
            }
            if is_ext(&text, "zip") {
                app.invoke_with("file.openZip", json!({"path": text}));
            } else {
                crate::payload::open_file(app, &text, loopcraft_engine::library::kind_of(&path));
            }
        } else if let Some(bytes) = file.bytes {
            let name = if file.name.is_empty() { "dropped".to_owned() } else { file.name };
            let bytes = bytes.to_vec();
            let kind = loopcraft_engine::library::kind_of(std::path::Path::new(&name));
            if is_ext(&name, "zip") && bytes.starts_with(b"PK") {
                open_bytes(app, true, name, bytes, None);
            } else {
                match kind {
                    "project" => open_bytes(app, false, name, bytes, None),
                    "midi" => {
                        let key = unique_memory_path(&name, &bytes);
                        if let Err(e) = app.session.add_midi_bytes(&key, bytes) {
                            app.status = e.to_string();
                        } else {
                            crate::payload::open_file(app, &key, kind);
                        }
                    }
                    "soundfont" => {
                        let safe = safe_filename(&name);
                        match app.session.load_soundfont_bytes(&safe, &bytes) {
                            Ok(key) => crate::payload::open_file(app, &key, kind),
                            Err(e) => app.status = e.to_string(),
                        }
                    }
                    _ => {
                        let safe = safe_filename(&name);
                        match app.session.load_sample_bytes(&safe, bytes) {
                            Ok(key) => crate::payload::open_file(app, &key, kind),
                            Err(e) => app.status = e.to_string(),
                        }
                    }
                }
            }
        }
    }
}

fn is_ext(name: &str, ext: &str) -> bool {
    std::path::Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// Strips directory separators and control characters from a picked or dropped file name.
fn safe_filename(filename: &str) -> String {
    let base: String = std::path::Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.chars().filter(|c| !c.is_control() && *c != '/' && *c != '\\').collect())
        .unwrap_or_default();
    if base.is_empty() { "import".to_owned() } else { base }
}

/// Allocates a content-addressed internal asset key while preserving the file's basename and
/// extension for display, kind detection, and decoding.
fn unique_memory_path(filename: &str, bytes: &[u8]) -> String {
    let base = safe_filename(filename);
    loopcraft_engine::memory_asset_key("browser", &base, bytes)
}

/// Continues a byte-based open that waited behind an unsaved-changes or render-job prompt.
pub(crate) fn run_staged_open(app: &mut LoopcraftApp, id: u64) {
    let Some(staged) = app.pending.staged_opens.remove(&id) else {
        app.pending.take_confirmed();
        return;
    };
    let confirmed = app.pending.take_confirmed();
    open_bytes_with_confirmed(app, staged.zip_only, staged.name, staged.bytes, confirmed);
}

/// Closes the root window through the window host; the close guard lets this one through.
fn close_window(app: &mut LoopcraftApp, ctx: &Context) {
    app.pending.leaving = true;
    let _ = WindowHost::of(ctx).act(egui::ViewportId::ROOT, WindowAction::Close);
}

/// The project's name for a question about it: its title, else its file's name.
fn project_name(app: &LoopcraftApp) -> String {
    let session = &app.session;
    if !session.project.title.trim().is_empty() {
        return session.project.title.clone();
    }
    session
        .path
        .as_ref()
        .and_then(|path| std::path::Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Untitled project".to_owned())
}

/// Opens or closes the About dialog as `session.view.about` says, so the command and the dialog
/// agree.
fn sync_about(app: &mut LoopcraftApp) {
    let open = app.dialogs.is_open::<HostedAbout>();
    if app.session.view.about && !open {
        let links = LINKS.iter().map(|(_, label, url)| AboutLink::new(*label, *url));
        let info = AboutInfo::new(
            "LoopCraft",
            "Beats, patterns and songs. Free and open source, written from scratch in Rust by the ArtCraft team and community.",
            // The dialog words the line ("Version {version}"): the number alone.
            env!("CARGO_PKG_VERSION"),
        )
        .links(links)
        .built_with("MIT OR Apache-2.0. The lettering is Roboto Condensed (SIL OFL 1.1).");
        // PLAN: the About dialog sets no automation key of its own (ui-patterns about.rs), so the button is keyed by its part `diagnostics` under the dialog's key, not necessarily `about.diagnostics` (tests_agent.rs:822 reads it).
        let diagnostics = FooterButton::new("Copy diagnostics", DialogRole::Other)
            .key("diagnostics")
            .tooltip("Copies the version, the system and the state of the audio engine, for a bug report");
        // Production's About is one page, one centred column: the name, the version, the blurb, the links one to a
        // line, the licence. It has no credits page (L-219).
        let about = HostedAbout::new(info, Credits::default()).layout(AboutLayout::Column).column(AboutColumn::Centred).pages(AboutPages::Single);
        app.dialogs.open(about.modeless().action(diagnostics));
    } else if !app.session.view.about
        && open
        && let Some(id) = app.dialogs.open_dialogs().into_iter().find(|d| d.key.as_deref() == Some("help.about")).map(|d| d.id)
    {
        app.dialogs.close_by_id(id);
    }
}

/// Takes the results the dialogs gave this pass and runs what each goes on to.
fn answers(app: &mut LoopcraftApp, ui: &Ui) {
    if let Some(about) = app.dialogs.get_mut::<HostedAbout>() {
        let (acted, link) = (about.take_action(), about.take_link());
        if let Some(url) = link {
            request_open(ui.ctx(), OpenRequest::url(url, true));
        }
        // What a bug report needs: the version, the system, the audio engine and the size of the project.
        if acted && let Some(report) = app.exec("help.diagnostics", json!({})) {
            ui.ctx().copy_text(serde_json::to_string_pretty(&report).unwrap_or_default());
            app.notice = "Diagnostics copied".into();
        }
    }
    if app.dialogs.take::<HostedAbout>().is_some() {
        app.session.view.about = false;
    }
    if let Some(result) = app.dialogs.take::<AskDialog>() {
        let prompt = app.pending.prompt.take();
        if let (Some(text), Some(waiting)) = (result.ok(), prompt.and_then(|waiting| waiting.answered(app))) {
            waiting.run(app, |app, (command, params)| name_given(app, command, params, &text));
        }
    }
    if let Some(result) = app.dialogs.take::<HostedUnsavedChangesDialog>() {
        let then = app.pending.unsaved.take();
        match (result.ok().map(|answer| answer.answer), then) {
            (Some(CloseAnswer::Save), Some(waiting)) => {
                if let Some(waiting) = answer_staged(app, waiting) {
                    save_first(app, waiting);
                }
            }
            (Some(CloseAnswer::DontSave), Some(waiting)) => {
                let asked_at = std::mem::take(&mut app.pending.asked_at);
                if let Some(waiting) = answer_staged(app, waiting) {
                    waiting.run(app, |app, (id, params)| go_on(app, &id, params, &asked_at));
                }
            }
            (_, Some(waiting)) => {
                app.pending.discard_staged_if_matching(&waiting.then.1);
            }
            _ => {}
        }
    }
    if let Some(result) = app.dialogs.take::<StandardPrompt>() {
        let choice = result.ok().map(|answer| answer.choice);
        let (jobs, replace) = (app.pending.jobs.take(), app.pending.replace.take());
        match (choice, jobs, replace) {
            // The command runs once the renders have ended (`jobs::show` sees to it), or now without them.
            (Some(PromptChoice::Proceed), Some(waiting), _) => {
                if let Some(waiting) = answer_staged(app, waiting)
                    && let Some(replaced) = app.jobs.after.replace(waiting)
                {
                    app.pending.discard_staged_if_matching(&replaced.then.1);
                }
            }
            (Some(PromptChoice::Alternate), Some(waiting), _) => {
                if let Some(waiting) = answer_staged(app, waiting) {
                    if let Some(dropped) = app.jobs.after.take() {
                        app.pending.discard_staged_if_matching(&dropped.then.1);
                    }
                    let _ = app.session.cancel_jobs(None);
                    waiting.run(app, |app, (id, params)| app.invoke_with(&id, params));
                }
            }
            // A template is replaced only when the command is told to, and only with the project
            // that was open when the user was asked; a preset's save replaces as it is.
            (Some(PromptChoice::Proceed), None, Some(Waiting { then: (command, _, asked, _), .. }))
                if command == "file.saveAsTemplate" && !std::sync::Arc::ptr_eq(&asked, &app.session.project) =>
            {
                app.status = "The project changed while you were asked: the template was not saved".into();
            }
            // The file it named went while it asked: it is not made anew, and one spelled otherwise
            // (`Mixing.loopproj` for `Mixing.LOOPPROJ`) is not replaced.
            (Some(PromptChoice::Proceed), None, Some(Waiting { then: (command, ref params, _, ref file), .. }))
                if command == "file.saveAsTemplate"
                    && params["name"].as_str().is_some_and(|name| template_file_taken(name, app.session.grants()).is_ok_and(|now| now != *file)) =>
            {
                app.status = "The template you were asked about is gone: the template was not saved".into();
            }
            (Some(PromptChoice::Proceed), None, Some(waiting)) => {
                if let Some(waiting) = waiting.answered(app) {
                    waiting.run(app, |app, (command, mut params, _, _)| {
                        if command == "file.saveAsTemplate" {
                            set_param(&mut params, "replace", json!(true));
                        }
                        drop(app.exec(command, params));
                    });
                }
            }
            (_, Some(jobs), _) => {
                app.pending.discard_staged_if_matching(&jobs.then.1);
            }
            _ => {}
        }
    }
    if let Some(result) = app.dialogs.take::<RecoveryDialog>() {
        let command = match result.ok().map(|choice| choice.answer) {
            Some(RecoveryAnswer::Recover) => "file.recover",
            Some(RecoveryAnswer::Discard) => "file.discardRecovery",
            // Dismissed: the copy stays, and is offered again at the next start.
            _ => return,
        };
        // An answer that is not the agent's to give leaves the question to the user.
        if app.exec(command, json!({})).is_none() {
            offer_recovery(app);
        }
    }
}

/// Runs `command` with `params` and the name the prompt was answered with.
fn name_given(app: &mut LoopcraftApp, command: &'static str, mut params: Value, text: &str) {
    set_param(&mut params, "name", json!(text.trim()));
    // Saving over a preset or a template of one's own is asked about first.
    let replaces = match command {
        "preset.save" => replaces_preset(app, &params).then(|| (params["name"].as_str().unwrap_or_default().to_owned(), None)),
        "file.saveAsTemplate" => params["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .and_then(|name| template_file_taken(name, app.session.grants()).ok().flatten())
            .map(|file| (file.rsplit_once('.').map_or(file.as_str(), |(stem, _)| stem).to_owned(), Some(file))),
        _ => None,
    };
    match replaces {
        Some((shown, file)) => ask_replace(app, command, params, shown, file),
        None => drop(app.exec(command, params)),
    }
}

/// Asks before `command` (`preset.save` or `file.saveAsTemplate`) with `params` replaces a preset
/// or a template the user has, named `name` as it is spelled (and kept in `file`, for a template).
fn ask_replace(app: &mut LoopcraftApp, command: &'static str, mut params: Value, name: String, file: Option<String>) {
    let (text, title) = if command == "file.saveAsTemplate" {
        // Replace replaces the template named here, as it is spelled, and no other.
        set_param(&mut params, "name", json!(name));
        (format!("You already have a template called \"{name}\"."), "Replace template?")
    } else {
        (format!("You already have a preset called \"{name}\"."), "Replace preset?")
    };
    let prompt = StandardPrompt::custom(text)
        .title(title)
        .button(PromptChoice::Proceed, "Replace")
        .button(PromptChoice::Cancel, "Cancel")
        .automation_key("confirm")
        .answer_key(PromptChoice::Proceed, "replace")
        .answer_key(PromptChoice::Cancel, "cancel");
    open_question(app, prompt);
    if let Some(old) = app.pending.jobs.take() {
        app.pending.discard_staged_if_matching(&old.then.1);
    }
    app.pending.replace = Some(Waiting::new(app, (command, params, app.session.project.clone(), file)));
}

/// Whether `preset.save` with these parameters would replace a preset the user has.
fn replaces_preset(app: &LoopcraftApp, p: &Value) -> bool {
    let (project, session) = (&app.session.project, &app.session);
    let at = |key: &str, selected: usize| p[key].as_u64().map_or(selected, |i| i as usize);
    let plugin = if p.get("slot").is_some() {
        project.mixer.get(at("insert", session.insert)).and_then(|track| track.effects.get(at("slot", 0))).map(|fx| &fx.plugin)
    } else {
        project.channels.get(at("channel", session.channel)).map(|channel| &channel.plugin)
    };
    plugin.zip(p["name"].as_str()).is_some_and(|(plugin, name)| loopcraft_engine::userpresets::find(plugin.kind, name, session.grants()).is_some())
}

/// Sets `params[key]`, making `params` an object first when it is none.
fn set_param(params: &mut Value, key: &str, value: Value) {
    if !params.is_object() {
        *params = json!({});
    }
    params[key] = value;
}

/// Sends the pick asked for since the last pass through the frame's host; it replaces one still
/// outstanding, which the service forgets.
fn send_pick(app: &mut LoopcraftApp, ui: &Ui) {
    let Some((dialog, then)) = app.pending.ask.take() else { return };
    let Some(host) = Env::of(ui).view().host().cloned() else {
        app.status = "No file chooser is available here".into();
        return;
    };
    let files = host.files();
    if files.browser_saves()
        && let Some(why) = dialog.browser_unsupported_reason()
    {
        app.status = why.into();
        return;
    }
    if let Some((old, _)) = app.pick.take() {
        files.forget(old);
    }
    app.pick = Some((files.pick(dialog.request()), then));
}

/// Answers the outstanding pick once its answer has come: a chosen path runs what waited for it,
/// a cancel drops it, and a chooser that could not show or a save that failed says so. A Save the
/// Unsaved question asked for goes on once its pick has left the project clean, and is dropped when
/// the pick ended without that.
fn answer_pick(app: &mut LoopcraftApp, ui: &Ui) {
    let host = Env::of(ui).view().host().cloned();
    let answered = match (&host, app.pick.as_ref()) {
        (Some(host), Some((id, _))) => host.files().take_answer(*id),
        _ => None,
    };
    if let Some(picked) = answered
        && let Some((_, waiting)) = app.pick.take()
    {
        match picked {
            Picked::Paths(paths) => {
                if let Some(path) = paths.into_iter().next() {
                    waiting.run(app, |app, then| run_then(app, then, path));
                }
            }
            Picked::Saved { path, .. } => {
                waiting.run(app, |app, then| run_then(app, then, path));
            }
            Picked::Contents(files) => {
                if let Some((name, bytes)) = files.into_iter().next() {
                    waiting.run(app, |app, then| run_then_bytes(app, then, name, bytes));
                }
            }
            Picked::Downloaded(name) => {
                app.notice = format!("Downloaded {name}");
            }
            Picked::Unavailable(why) => {
                app.status = format!("No file chooser could be shown ({why})");
            }
            Picked::Failed(why) => {
                app.status = why;
            }
            _ => {}
        }
    }
    let waiting = app.pick.is_some() || app.pending.ask.is_some();
    if !app.session.dirty {
        if let Some(waiting) = app.pending.after_save.take() {
            waiting.run(app, after_saved);
        }
    } else if !waiting && let Some(dropped) = app.pending.after_save.take() {
        app.pending.discard_staged_if_matching(&dropped.then.1);
    }
}

/// Applies the audio editor's edits and saves, then goes on to `waiting`. Where either fails, the project stays
/// open with the reason in the hint bar.
fn save_first(app: &mut LoopcraftApp, waiting: Waiting) {
    // What the save says, and only that, is in the hint bar once it has run.
    app.status.clear();
    app.pending.plugins_asked_at = None;
    if app.exec("audio.commit", json!({})).is_none() {
        app.pending.discard_staged_if_matching(&waiting.then.1);
        return;
    }
    app.invoke("file.save");
    // A save that asks for its path goes on once the pick has saved.
    if app.session.dirty {
        if let Some(replaced) = app.pending.after_save.replace(waiting) {
            app.pending.discard_staged_if_matching(&replaced.then.1);
        }
    } else {
        waiting.run(app, after_saved);
    }
}

/// Runs `id`, which waited for a Save the Unsaved question asked for, now that the save has left
/// the project clean; but not where the save warned (a plugin whose current settings it could not
/// keep): the warning stays in the hint bar and the project stays open, so that it is read before
/// what it warns about is gone. The command run again goes on, with nothing unsaved to ask about.
/// A plugin's state that moves on right after the save is no reason to ask again; a take that began
/// while the question or the pick was up is.
fn after_saved(app: &mut LoopcraftApp, (id, params): (String, Value)) {
    if app.status.is_empty() {
        app.finish_work_under_way();
        app.pending.confirmed = !app.has_unsaved_work();
        app.invoke_with(&id, params);
    } else {
        app.pending.discard_staged_if_matching(&params);
        app.status = format!("{} (saved; the project stays open so this can be read: choose the command again to go on)", app.status);
    }
}

/// Runs `id`, for which the user let the work up to `let_go` go: work done since is asked about in
/// its turn.
fn go_on(app: &mut LoopcraftApp, id: &str, params: Value, let_go: &Work) {
    let still = is_still_let_go(app, let_go);
    if !still && app.has_unsaved_work() {
        ask_unsaved(app, id, params);
    } else {
        // `invoke_with` takes this word once, for this call only.
        app.pending.confirmed = still;
        app.invoke_with(id, params);
    }
}

/// Whether the project is still at `let_go`, with the work done since taken in. What plugins
/// changed is asked about only once more: one that automation moves, or whose settings never read
/// the same, would bring the question up for ever.
fn is_still_let_go(app: &mut LoopcraftApp, let_go: &Work) -> bool {
    app.finish_work_under_way();
    let without_plugins = app.work();
    app.session.take_in_plugin_edits();
    let work = app.work();
    if work == without_plugins {
        return without_plugins == *let_go;
    }
    let asked_at = app.pending.plugins_asked_at.replace(work);
    without_plugins == *let_go && asked_at.as_ref() == Some(let_go)
}

/// Runs what waited for `path`.
fn run_then(app: &mut LoopcraftApp, then: Then, path: PathBuf) {
    let text = path.to_string_lossy().into_owned();
    match then {
        Then::Run(id, mut params, let_go) => {
            set_param(&mut params, "path", json!(text));
            match let_go {
                Some(work) => go_on(app, id, params, &work),
                None => app.invoke_with(id, params),
            }
        }
        Then::Set(id, mut params, field) => {
            set_param(&mut params, field, json!(text));
            app.exec(id, params);
        }
        Then::Folder(id, mut params) => {
            set_param(&mut params, "path", json!(text));
            app.exec(id, params);
        }
        Then::SoundFont(expected) => {
            if let Some(dialog) = app.session.view.midi_import.as_mut()
                && crate::midiimport::params_of(dialog) == expected
            {
                dialog.options.soundfont = text;
            }
        }
        Then::Export(pending) => export::finish(app, pending, path),
    }
}

/// Runs what waited for a browser pick whose answer carries file bytes (`Picked::Contents`).
fn run_then_bytes(app: &mut LoopcraftApp, then: Then, name: String, bytes: Vec<u8>) {
    match then {
        Then::Run("file.open", _, let_go) => open_bytes(app, false, name, bytes, let_go),
        Then::Run("file.openZip", _, let_go) => open_bytes(app, true, name, bytes, let_go),
        Then::Run("file.importSample", mut params, _) => {
            let safe = safe_filename(&name);
            if is_ext(&name, "sf2") {
                match app.session.load_soundfont_bytes(&safe, &bytes) {
                    Ok(key) => {
                        app.exec("channel.add", crate::payload::channel_for(&key, "soundfont"));
                    }
                    Err(e) => app.status = e.to_string(),
                }
            } else {
                match app.session.load_sample_bytes(&safe, bytes) {
                    Ok(key) => {
                        set_param(&mut params, "path", json!(key));
                        app.invoke_with("file.importSample", params);
                    }
                    Err(e) => app.status = e.to_string(),
                }
            }
        }
        Then::Run("channel.sample", mut params, _) => {
            let target = params["channel"].as_u64().map_or(app.session.channel, |c| c as usize);
            let Some(kind) = app.session.project.channels.get(target).map(|ch| ch.plugin.kind) else {
                app.status = format!("channel {target} does not exist");
                return;
            };
            let is_sf2 = is_ext(&name, "sf2");
            let safe = safe_filename(&name);
            let loaded = if kind == loopcraft_project::PluginKind::SoundFont {
                if !is_sf2 {
                    app.status = format!("{name}: a {} channel only loads SoundFont (.sf2) files", kind.label());
                    return;
                }
                app.session.load_soundfont_bytes(&safe, &bytes)
            } else {
                if is_sf2 {
                    app.status = format!("{name}: a {} channel cannot load a SoundFont (.sf2)", kind.label());
                    return;
                }
                app.session.load_sample_bytes(&safe, bytes)
            };
            match loaded {
                Ok(key) => {
                    set_param(&mut params, "path", json!(key));
                    app.invoke_with("channel.sample", params);
                }
                Err(e) => app.status = e.to_string(),
            }
        }
        Then::Run("pads.load", mut params, _) => {
            let safe = safe_filename(&name);
            match app.session.load_sample_bytes(&safe, bytes) {
                Ok(key) => {
                    set_param(&mut params, "path", json!(key));
                    app.invoke_with("pads.load", params);
                }
                Err(e) => app.status = e.to_string(),
            }
        }
        Then::Set(id, mut params, field) => {
            let safe = safe_filename(&name);
            match app.session.load_sample_bytes(&safe, bytes) {
                Ok(key) => {
                    set_param(&mut params, field, json!(key));
                    app.exec(id, params);
                }
                Err(e) => app.status = e.to_string(),
            }
        }
        Then::Run("file.importMidi", mut params, let_go) => {
            let key = unique_memory_path(&name, &bytes);
            match app.session.add_midi_bytes(&key, bytes) {
                Ok(()) => {
                    set_param(&mut params, "path", json!(key));
                    match let_go {
                        Some(work) => go_on(app, "file.importMidi", params, &work),
                        None => app.invoke_with("file.importMidi", params),
                    }
                }
                Err(e) => app.status = e.to_string(),
            }
        }
        Then::SoundFont(expected) => {
            let safe = safe_filename(&name);
            match app.session.load_soundfont_bytes(&safe, &bytes) {
                Ok(key) => {
                    if let Some(dialog) = app.session.view.midi_import.as_mut()
                        && crate::midiimport::params_of(dialog) == expected
                    {
                        dialog.options.soundfont = key;
                    }
                }
                Err(e) => app.status = e.to_string(),
            }
        }
        Then::Run("channel.loadState", params, _) => {
            let channel = params["channel"].as_u64().map(|c| c as usize);
            match app.session.load_channel_state_bytes(channel, &name, &bytes) {
                Ok(out) => {
                    app.status.clear();
                    app.show_warnings(&out);
                }
                Err(e) => app.status = e.to_string(),
            }
        }
        Then::Run("mixer.loadState", params, _) => {
            let insert = params["insert"].as_u64().map(|i| i as usize);
            match app.session.load_mixer_state_bytes(insert, &name, &bytes) {
                Ok(out) => {
                    app.status.clear();
                    app.show_warnings(&out);
                }
                Err(e) => app.status = e.to_string(),
            }
        }
        _ => app.status = "This action is not supported in the browser yet".into(),
    }
}

fn open_bytes(app: &mut LoopcraftApp, zip_only: bool, name: String, bytes: Vec<u8>, let_go: Option<Work>) {
    let confirmed = let_go.is_some_and(|work| is_still_let_go(app, &work));
    app.pending.plugins_asked_at = None;
    open_bytes_with_confirmed(app, zip_only, name, bytes, confirmed);
}

fn open_bytes_with_confirmed(app: &mut LoopcraftApp, zip_only: bool, name: String, bytes: Vec<u8>, confirmed: bool) {
    let cmd = if zip_only { "file.openZip" } else { "file.open" };
    if app.session.jobs.busy() {
        let id = app.pending.stage_open(StagedOpen { zip_only, name, bytes });
        ask_jobs(app, cmd, json!({"_staged": id}));
        return;
    }
    if !confirmed {
        app.take_in_work();
        if app.has_unsaved_work() {
            app.pending.plugins_asked_at = None;
            let id = app.pending.stage_open(StagedOpen { zip_only, name, bytes });
            ask_unsaved(app, cmd, json!({"_staged": id}));
            return;
        }
    }
    let is_zip = zip_only || (is_ext(&name, "zip") && bytes.starts_with(b"PK"));
    let result = if is_zip {
        app.session.open_zip_bytes(&name, &bytes)
    } else {
        app.session.open_project_bytes(&name, &bytes).map(|warnings| json!({"warnings": warnings}))
    };
    match result {
        Ok(out) => {
            app.status.clear();
            app.notice.clear();
            app.show_warnings(&out);
        }
        Err(e) => app.status = e.to_string(),
    }
}

/// The one-line prompt (renaming, a title, a template's name): a form over the text, which comes
/// selected so that typing replaces it. Keys: `prompt.text`, `prompt.ok`, `prompt.cancel`.
struct AskDialog {
    title: String,
    text: String,
    /// The text is still to be selected: asked for on the first pass only.
    select: bool,
}

impl StackDialog for AskDialog {
    type Result = String;

    fn id(&self) -> DialogId {
        dialog_id("prompt")
    }

    fn key(&self) -> Option<&str> {
        Some("prompt")
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<String>> {
        let select = std::mem::take(&mut self.select);
        let label = self.title.clone();
        let mut open = true;
        let output = FormDialog::new(self.title.clone(), Bind::bound(&mut self.text))
            .opened(Bind::bound(&mut open))
            .alt_resets(false)
            .automation_key("prompt")
            .show(ui, |ui, _, text| {
                let _ = TextField::new(label.clone(), Bind::bound(text)).select_all(select).automation_key("prompt.text").show(ui);
                true
            });
        match (output.accepted, output.closed) {
            (Some(text), _) => Some(DialogResult::Ok(text)),
            (None, Some(_)) => Some(DialogResult::Cancel),
            (None, None) => None,
        }
    }

    fn confirm(&mut self, _: &Context) -> Option<String> {
        Some(self.text.clone())
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({"text": self.text}))
    }

    fn set_json_field(&mut self, _: &Context, field: &str, value: Value) -> Result<(), String> {
        match (field, value.as_str()) {
            ("text", Some(text)) => {
                self.text = text.to_owned();
                Ok(())
            }
            ("text", None) => Err("`text` takes a string".to_owned()),
            _ => Err(format!("the prompt has no field `{field}`")),
        }
    }
}

#[cfg(test)]
#[path = "../../audiofile/src/sf2_fixture.rs"]
mod sf2_fixture;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use craft::ui::contract::OsFile;
    use loopcraft_dsp::AudioBuffer;
    use loopcraft_engine::Session;

    use super::*;
    use crate::rig::Rig;

    fn project_bytes(bpm: f64) -> Vec<u8> {
        let mut s = Session::default();
        s.execute("transport.tempo", &json!({"bpm": bpm})).unwrap();
        s.project_json_bytes().unwrap().0
    }

    fn wav_bytes() -> Vec<u8> {
        wav_bytes_repeats(64)
    }

    fn wav_bytes_repeats(repeats: usize) -> Vec<u8> {
        let buf = AudioBuffer { sample_rate: 44100, channels: vec![[0.0, 0.25, -0.25, 0.0].repeat(repeats)] };
        loopcraft_audiofile::encode_wav(&buf, loopcraft_audiofile::WavFormat::Pcm16)
    }

    fn midi_bytes() -> Vec<u8> {
        let mut s = Session::default();
        s.execute("channel.add", &json!({"kind": "pluck", "name": "Keys"})).unwrap();
        s.execute("note.add", &json!({"start": 0, "len": 96, "key": 60})).unwrap();
        s.export_midi_bytes(&json!({"what": "pattern"})).unwrap().0
    }

    #[test]
    fn picked_contents_open_import_and_load_state_without_paths() {
        let mut rig = Rig::with(Session::default(), 0.05);

        // Open a project from Picked::Contents.
        rig.files().queue(Picked::Contents(vec![("picked.loopproj".into(), project_bytes(142.0))]));
        rig.h.state_mut().invoke("file.open");
        rig.frames(3);
        assert_eq!(rig.app().session.project.tempo, 142.0);
        assert!(rig.app().session.path.is_none() && !rig.app().session.dirty);

        // Open a zip package from Picked::Contents.
        let mut pack = Session::default();
        pack.add_sample("mem/kick.wav", AudioBuffer { sample_rate: 44100, channels: vec![vec![0.2; 400]] });
        pack.execute("channel.add", &json!({"kind": "sampler", "sample": "mem/kick.wav"})).unwrap();
        let (zip, _) = pack.export_zip_bytes().unwrap();
        rig.files().queue(Picked::Contents(vec![("pack.zip".into(), zip)]));
        rig.h.state_mut().invoke("file.openZip");
        rig.frames(3);
        assert!(rig.app().session.path.is_none());
        let packed_sample = rig.app().session.project.channels.last().unwrap().plugin.sample.clone();
        assert!(rig.app().session.sample(&packed_sample).is_some());

        // Import an audio sample from Picked::Contents under a unique internal key.
        let before_channels = rig.app().session.project.channels.len();
        rig.files().queue(Picked::Contents(vec![("clap.wav".into(), wav_bytes())]));
        rig.h.state_mut().invoke("file.importSample");
        rig.frames(3);
        assert_eq!(rig.app().session.project.channels.len(), before_channels + 1);
        let clap_key = rig.app().session.project.channels.last().unwrap().plugin.sample.clone();
        assert!(clap_key.starts_with("memory/") && clap_key.ends_with("/clap.wav"), "{clap_key}");
        assert_eq!(rig.app().session.project.channels.last().unwrap().name, "clap");
        assert!(rig.app().session.sample(&clap_key).is_some());

        // Import MIDI from Picked::Contents opens the MIDI import dialog.
        rig.files().queue(Picked::Contents(vec![("riff.mid".into(), midi_bytes())]));
        rig.h.state_mut().invoke("file.importMidi");
        rig.frames(3);
        let midi_key = rig.app().session.view.midi_import.as_ref().map(|d| d.path.clone()).unwrap_or_default();
        assert!(midi_key.starts_with("browser/") && midi_key.ends_with("/riff.mid"), "{midi_key}");
        rig.h.state_mut().session.view.midi_import = None;

        // Load channel and mixer states from Picked::Contents with undo support.
        let mut src = Session::default();
        src.execute("channel.add", &json!({"kind": "pluck", "name": "Harp"})).unwrap();
        let harp = src.channel;
        let (chan_state, _) = src.channel_state_bytes(Some(harp)).unwrap();
        rig.files().queue(Picked::Contents(vec![("harp.loopchan".into(), chan_state)]));
        rig.h.state_mut().pick(FileDialog::OpenChannelState, Then::Run("channel.loadState", json!({"channel": 0}), None));
        rig.frames(3);
        assert_eq!(rig.app().session.project.channels[0].plugin.kind, loopcraft_project::PluginKind::Pluck);
        rig.run("edit.undo", json!({}));
        assert_ne!(rig.app().session.project.channels[0].plugin.kind, loopcraft_project::PluginKind::Pluck);

        src.execute("mixer.addEffect", &json!({"insert": 1, "kind": "reverb"})).unwrap();
        let (mix_state, _) = src.mixer_state_bytes(Some(1)).unwrap();
        rig.files().queue(Picked::Contents(vec![("fx.loopmix".into(), mix_state)]));
        rig.h.state_mut().pick(FileDialog::OpenMixerState, Then::Run("mixer.loadState", json!({"insert": 2}), None));
        rig.frames(3);
        assert_eq!(rig.app().session.project.mixer[2].effects.len(), 1);
        rig.run("edit.undo", json!({}));
        assert!(rig.app().session.project.mixer[2].effects.is_empty());

        // Picked::Downloaded reports notice and leaves session.path unset.
        rig.files().queue(Picked::Downloaded("song.loopproj".into()));
        rig.h.state_mut().pick(FileDialog::Save, Then::Run("file.save", json!({}), None));
        rig.frames(3);
        assert_eq!(rig.app().notice, "Downloaded song.loopproj");
        assert!(rig.app().session.path.is_none());
    }

    #[test]
    fn dropped_bytes_open_projects_import_assets_and_respect_unsaved_guard() {
        let mut rig = Rig::with(Session::default(), 0.05);
        let drop_file = |name: &str, bytes: Vec<u8>| {
            let mut file = OsFile::default();
            file.name = name.into();
            file.bytes = Some(Arc::from(bytes));
            file
        };

        // Clean drop of a project opens immediately.
        dropped_files(rig.h.state_mut(), vec![drop_file("first.loopproj", project_bytes(115.0))]);
        assert_eq!(rig.app().session.project.tempo, 115.0);

        // Dirty project: dropping another project asks before discarding, then opens on Don't Save.
        rig.run("transport.tempo", json!({"bpm": 99.0}));
        dropped_files(rig.h.state_mut(), vec![drop_file("second.loopproj", project_bytes(150.0))]);
        assert_eq!(rig.app().session.project.tempo, 99.0);
        assert!(rig.app().dialogs.is_open::<HostedUnsavedChangesDialog>());
        rig.frames(2);
        rig.click("confirm.dontSave");
        rig.frames(3);
        assert_eq!(rig.app().session.project.tempo, 150.0);
        assert!(rig.app().session.path.is_none() && !rig.app().session.dirty);

        // Dropped audio and MIDI bytes import without filesystem paths, using distinct keys.
        dropped_files(rig.h.state_mut(), vec![drop_file("snare.wav", wav_bytes())]);
        let snare_key = rig.app().session.project.channels.last().unwrap().plugin.sample.clone();
        assert!(snare_key.starts_with("memory/") && snare_key.ends_with("/snare.wav"), "{snare_key}");
        assert!(rig.app().session.sample(&snare_key).is_some());
        dropped_files(rig.h.state_mut(), vec![drop_file("drop.mid", midi_bytes())]);
        let drop_midi_key = rig.app().session.view.midi_import.as_ref().map(|d| d.path.clone()).unwrap_or_default();
        assert!(drop_midi_key.starts_with("browser/") && drop_midi_key.ends_with("/drop.mid"), "{drop_midi_key}");
    }

    #[test]
    fn duplicate_browser_filenames_keep_distinct_assets() {
        let mut rig = Rig::with(Session::default(), 0.05);
        rig.files().queue(Picked::Contents(vec![("kick.wav".into(), wav_bytes_repeats(32))]));
        rig.h.state_mut().invoke("file.importSample");
        rig.frames(3);
        let first_idx = rig.app().session.project.channels.len() - 1;
        let first_key = rig.app().session.project.channels[first_idx].plugin.sample.clone();
        assert_eq!(rig.app().session.sample(&first_key).unwrap().frames(), 128);

        rig.files().queue(Picked::Contents(vec![("kick.wav".into(), wav_bytes_repeats(80))]));
        rig.h.state_mut().invoke("file.importSample");
        rig.frames(3);
        let second_key = rig.app().session.project.channels.last().unwrap().plugin.sample.clone();
        assert_ne!(first_key, second_key);
        assert_eq!(rig.app().session.sample(&first_key).unwrap().frames(), 128);
        assert_eq!(rig.app().session.sample(&second_key).unwrap().frames(), 320);
    }

    #[test]
    fn staged_byte_opens_stay_bound_to_their_own_job_continuation() {
        let dir = crate::rig::sandbox("staged-open-jobs");
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::default();
        session.execute("file.openDemo", &json!({})).unwrap();
        session.jobs.sliced = true;
        // A long song ensures the sliced render stays active across the prompt frames.
        session.execute("playlist.addClip", &json!({"start": loopcraft_project::PPQ * 4 * 200})).unwrap();
        session.dirty = false;
        let out = dir.join("mix.wav");
        session.execute("file.export", &json!({"path": out.to_str().unwrap(), "background": true, "mode": "song"})).unwrap();
        let mut rig = Rig::with(session, 0.25);
        assert!(rig.app().session.jobs.busy());

        let drop_file = |name: &str, bytes: Vec<u8>| {
            let mut file = OsFile::default();
            file.name = name.into();
            file.bytes = Some(Arc::from(bytes));
            file
        };
        // Drop project A and choose Wait.
        dropped_files(rig.h.state_mut(), vec![drop_file("a.loopproj", project_bytes(125.0))]);
        rig.frames(2);
        rig.click("confirm.wait");
        rig.frames(2);
        // Drop project B and choose Keep working: A's staged bytes must stay queued.
        dropped_files(rig.h.state_mut(), vec![drop_file("b.loopproj", project_bytes(160.0))]);
        rig.frames(2);
        rig.click("confirm.keepworking");
        rig.frames(2);

        while rig.app().session.jobs.busy() {
            rig.h.state_mut().session.poll_jobs();
        }
        rig.frames(4);
        if rig.app().dialogs.is_open::<HostedUnsavedChangesDialog>() {
            rig.click("confirm.dontSave");
            rig.frames(3);
        }
        assert_eq!(rig.app().session.project.tempo, 125.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_byte_opens_are_discarded_when_save_is_cancelled_aborted_or_replaced() {
        let mut rig = Rig::with(Session::default(), 0.05);
        let drop_file = |name: &str, bytes: Vec<u8>| {
            let mut file = OsFile::default();
            file.name = name.into();
            file.bytes = Some(Arc::from(bytes));
            file
        };

        // Dirty untitled project -> drop project -> choose Save -> cancel Save pick.
        rig.run("transport.tempo", json!({"bpm": 103.0}));
        dropped_files(rig.h.state_mut(), vec![drop_file("next.loopproj", project_bytes(142.0))]);
        assert_eq!(rig.app().pending.staged_opens.len(), 1);
        rig.frames(2);
        rig.files().queue(Picked::Paths(Vec::new()));
        rig.click("confirm.save");
        rig.frames(3);
        assert!(rig.app().pending.after_save.is_none());
        assert!(rig.app().pending.staged_opens.is_empty(), "cancelled Save pick must discard staged bytes");
        assert_eq!(rig.app().session.project.tempo, 103.0);

        // after_saved warning abort must discard staged bytes instead of leaking them.
        let id = rig.h.state_mut().pending.stage_open(StagedOpen { zip_only: false, name: "warn.loopproj".into(), bytes: project_bytes(155.0) });
        rig.h.state_mut().status = "a plugin could not keep its state".into();
        after_saved(rig.h.state_mut(), ("file.open".into(), json!({"_staged": id})));
        assert!(rig.app().pending.staged_opens.is_empty());

        // Replacing app.jobs.after discards the superseded continuation's staged bytes.
        let dir = crate::rig::sandbox("staged-open-replace");
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::default();
        session.execute("file.openDemo", &json!({})).unwrap();
        session.jobs.sliced = true;
        session.execute("playlist.addClip", &json!({"start": loopcraft_project::PPQ * 4 * 200})).unwrap();
        session.dirty = false;
        let out = dir.join("mix.wav");
        session.execute("file.export", &json!({"path": out.to_str().unwrap(), "background": true, "mode": "song"})).unwrap();
        let mut busy_rig = Rig::with(session, 0.25);
        assert!(busy_rig.app().session.jobs.busy());

        dropped_files(busy_rig.h.state_mut(), vec![drop_file("old.loopproj", project_bytes(110.0))]);
        busy_rig.frames(2);
        busy_rig.click("confirm.wait");
        busy_rig.frames(2);
        assert_eq!(busy_rig.app().pending.staged_opens.len(), 1);
        let old_id = busy_rig.app().pending.staged_opens.keys().copied().next().unwrap();

        dropped_files(busy_rig.h.state_mut(), vec![drop_file("new.loopproj", project_bytes(120.0))]);
        busy_rig.frames(2);
        busy_rig.click("confirm.wait");
        busy_rig.frames(2);
        assert!(!busy_rig.app().pending.staged_opens.contains_key(&old_id));
        assert_eq!(busy_rig.app().pending.staged_opens.len(), 1);

        let _ = busy_rig.h.state_mut().session.cancel_jobs(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_job_discards_prior_queued_open_continuation() {
        let dir = crate::rig::sandbox("staged-open-cancel-job");
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::default();
        session.execute("file.openDemo", &json!({})).unwrap();
        session.jobs.sliced = true;
        session.execute("playlist.addClip", &json!({"start": loopcraft_project::PPQ * 4 * 200})).unwrap();
        session.dirty = false;
        let out = dir.join("mix.wav");
        session.execute("file.export", &json!({"path": out.to_str().unwrap(), "background": true, "mode": "song"})).unwrap();
        let mut rig = Rig::with(session, 0.25);

        let drop_file = |name: &str, bytes: Vec<u8>| {
            let mut file = OsFile::default();
            file.name = name.into();
            file.bytes = Some(Arc::from(bytes));
            file
        };
        dropped_files(rig.h.state_mut(), vec![drop_file("a.loopproj", project_bytes(125.0))]);
        rig.frames(2);
        rig.click("confirm.wait");
        rig.frames(2);
        dropped_files(rig.h.state_mut(), vec![drop_file("b.loopproj", project_bytes(160.0))]);
        rig.frames(2);
        rig.click("confirm.canceljob");
        rig.frames(5);
        assert_eq!(rig.app().session.project.tempo, 160.0);
        assert!(rig.app().jobs.after.is_none());
        assert!(rig.app().pending.staged_opens.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn browser_asset_keys_differ_across_sessions_and_save_folders_report_unsupported() {
        let mut rig_a = Rig::with(Session::default(), 0.05);
        rig_a.files().queue(Picked::Contents(vec![("kick.wav".into(), wav_bytes_repeats(32))]));
        rig_a.h.state_mut().invoke("file.importSample");
        rig_a.frames(3);
        let key_a = rig_a.app().session.project.channels.last().unwrap().plugin.sample.clone();

        let mut rig_b = Rig::with(Session::default(), 0.05);
        rig_b.files().queue(Picked::Contents(vec![("kick.wav".into(), wav_bytes_repeats(80))]));
        rig_b.h.state_mut().invoke("file.importSample");
        rig_b.frames(3);
        let key_b = rig_b.app().session.project.channels.last().unwrap().plugin.sample.clone();
        assert_ne!(key_a, key_b);
        assert!(key_a.starts_with("memory/") && key_a.ends_with("/kick.wav"));
        assert!(key_b.starts_with("memory/") && key_b.ends_with("/kick.wav"));

        assert!(FileDialog::Save.browser_unsupported_reason().is_some());
        assert!(FileDialog::ExportFolder.browser_unsupported_reason().is_some());
        assert!(FileDialog::Open.browser_unsupported_reason().is_none());
    }

    #[test]
    fn reimporting_identical_browser_sample_preserves_pending_audio_edits() {
        let mut rig = Rig::with(Session::default(), 0.05);
        let kick = wav_bytes_repeats(32);
        rig.files().queue(Picked::Contents(vec![("kick.wav".into(), kick.clone())]));
        rig.h.state_mut().invoke("file.importSample");
        rig.frames(3);
        let ch = rig.app().session.channel;
        rig.run("audio.edit", json!({"channel": ch}));
        rig.run("audio.op", json!({"op": "reverse"}));
        assert!(rig.app().session.editor_pending());

        // Re-importing identical bytes via picker must preserve pending edits.
        rig.files().queue(Picked::Contents(vec![("kick.wav".into(), kick.clone())]));
        rig.h.state_mut().invoke("file.importSample");
        rig.frames(3);
        assert!(rig.app().session.editor_pending(), "picker re-import must keep pending edits");

        // Re-importing identical bytes via drag-and-drop must also preserve pending edits.
        let mut file = OsFile::default();
        file.name = "kick.wav".into();
        file.bytes = Some(Arc::from(kick));
        dropped_files(rig.h.state_mut(), vec![file]);
        assert!(rig.app().session.editor_pending(), "drop re-import must keep pending edits");
    }

    #[test]
    fn channel_sample_rejects_soundfont_for_audio_channel() {
        let mut rig = Rig::with(Session::default(), 0.05);
        rig.files().queue(Picked::Contents(vec![("kick.wav".into(), wav_bytes_repeats(32))]));
        rig.h.state_mut().invoke("file.importSample");
        rig.frames(3);
        let ch = rig.app().session.channel;
        let orig_sample = rig.app().session.project.channels[ch].plugin.sample.clone();

        rig.files().queue(Picked::Contents(vec![("gm.sf2".into(), sf2_fixture::tiny())]));
        rig.h.state_mut().pick(FileDialog::ImportAudio, Then::Run("channel.sample", json!({"channel": ch}), None));
        rig.frames(3);
        assert!(rig.app().status.contains("cannot load a SoundFont"), "{}", rig.app().status);
        assert_eq!(rig.app().session.project.channels[ch].plugin.sample, orig_sample);
        assert!(rig.app().session.sample(&orig_sample).is_some());
    }
}
