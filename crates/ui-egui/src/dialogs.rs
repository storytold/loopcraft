//! File dialogs, prompts, confirmation, recovery, exit and the update outcome.

use serde_json::Value;

use crate::export;

/// The file dialogs the app opens, one per kind of file it reads or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDialog {
    Open,
    Save,
    ExportWav,
    ImportAudio,
    ImportMidi,
    ExportMidi,
    /// A folder to write several files into.
    ExportFolder,
    ExportFlac,
    ExportMp3,
    ExportOgg,
    /// A folder to look for installed plugins in.
    PluginFolder,
    ExportZip,
    OpenZip,
    /// A mixer track state (`.loopmix`) to write, and one to read.
    SaveMixerState,
    OpenMixerState,
    /// A channel state (`.loopchan`) to write, and one to read.
    SaveChannelState,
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

    /// The host pick request for this dialog: its filters and file names.
    #[allow(dead_code)] // P3(shell-w6): sh.A6
    pub(crate) fn request(self) -> craft::host::PickRequest {
        todo!("sh.A6")
    }
}

/// What an answered pick runs: a command with the path in its parameters, the same for a folder, or
/// the export that waits for its path.
#[allow(dead_code)] // P3(shell-w6): sh.A7
pub(crate) enum Then {
    /// Sets `params["path"]` and runs the command again.
    Run(&'static str, Value),
    /// As `Run`, for a folder.
    Folder(&'static str, Value),
    /// Finishes an export with the picked path.
    Export(export::Pending),
}

/// The open prompt, the confirmation and the chosen exit, held here and not in app fields.
#[derive(Default)]
#[allow(dead_code)] // P3(shell-w6): sh.A12
pub(crate) struct Pending {}

/// Runs once per root pass: the update check, the dialogs, then their results and the
/// continuations, and answers the outstanding pick.
#[allow(dead_code)] // P3(shell-w6): sh.A12
pub(crate) fn show(app: &mut crate::LoopcraftApp, ui: &mut egui::Ui) {
    let _ = (app, ui);
    todo!("sh.A12")
}

/// Whether the window may close now, or the exit waits on a prompt.
#[allow(dead_code)] // P3(shell-w6): sh.A12
pub(crate) fn close_requested(app: &mut crate::LoopcraftApp) -> craft::ui::shell::embed::CloseDecision {
    let _ = app;
    todo!("sh.A12")
}

/// Opens the OS files the shell reports: a zip through `file.openZip`, any other through
/// `payload::open_file`.
#[allow(dead_code)] // P3(shell-w6): sh.A12
pub(crate) fn dropped_files(app: &mut crate::LoopcraftApp, files: Vec<craft::ui::contract::OsFile>) {
    let _ = (app, files);
    todo!("sh.A12")
}
