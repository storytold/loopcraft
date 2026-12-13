//! The operating system's own accessibility settings: high contrast, text scale and reduced
//! motion, which interface scale, high contrast and reduce motion follow unless the user set them
//! in Settings.
//!
//! - Windows: the contrast theme, Accessibility ▸ Text size and Visual effects ▸ Animation
//!   effects, as the system's view settings report them.
//! - macOS: Accessibility ▸ Display ▸ Increase contrast and Reduce motion (`defaults`). macOS has
//!   no text size for every app, so the interface scale stays as it comes there.
//! - Linux and the BSDs: the desktop's high-contrast switch, text scaling factor and animations
//!   (`gsettings`, which GNOME and the desktops built on it keep).
//!
//! The settings are read once as the window opens, then on a thread of its own every few
//! seconds; a change is handed over a channel and wakes the window, so the interface thread never
//! waits on the system.

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use loopcraft_ui_egui::{SystemSettingsHost, SystemSight};

/// How often the settings are read again.
const EVERY: Duration = Duration::from_secs(3);

pub struct SystemSettings {
    /// What was read as the window opened, until the app takes it.
    first: Option<SystemSight>,
    /// Later changes; none where the thread could not be started.
    changes: Option<Receiver<SystemSight>>,
}

impl SystemSettings {
    pub fn new(ctx: egui::Context) -> Self {
        let first = read();
        let (tx, rx) = mpsc::channel();
        let watching = std::thread::Builder::new().name("system settings".into()).spawn(move || {
            let mut last = first;
            loop {
                std::thread::sleep(EVERY);
                let now = read();
                if now != last {
                    // The app is gone: so is the reason to look.
                    if tx.send(now).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    last = now;
                }
            }
        });
        SystemSettings { first: Some(first), changes: watching.is_ok().then_some(rx) }
    }
}

impl SystemSettingsHost for SystemSettings {
    fn poll(&mut self) -> Option<SystemSight> {
        let latest = self.changes.as_ref().and_then(|changes| changes.try_iter().last());
        latest.or_else(|| self.first.take())
    }
}

#[cfg(windows)]
fn read() -> SystemSight {
    use windows::UI::ViewManagement::{AccessibilitySettings, UISettings};
    let view = UISettings::new().ok();
    SystemSight {
        high_contrast: AccessibilitySettings::new().and_then(|settings| settings.HighContrast()).ok(),
        text_scale: view.as_ref().and_then(|view| view.TextScaleFactor().ok()),
        reduce_motion: view.as_ref().and_then(|view| view.AnimationsEnabled().ok()).map(|on| !on),
    }
}

#[cfg(target_os = "macos")]
fn read() -> SystemSight {
    let universal = |key: &str| said(&["defaults", "read", "com.apple.universalaccess", key]).as_deref().and_then(boolean);
    SystemSight { high_contrast: universal("increaseContrast"), text_scale: None, reduce_motion: universal("reduceMotion") }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn read() -> SystemSight {
    let setting = |schema: &str, key: &str| said(&["gsettings", "get", schema, key]);
    SystemSight {
        high_contrast: setting("org.gnome.desktop.a11y.interface", "high-contrast").as_deref().and_then(boolean),
        text_scale: setting("org.gnome.desktop.interface", "text-scaling-factor").as_deref().and_then(number),
        reduce_motion: setting("org.gnome.desktop.interface", "enable-animations").as_deref().and_then(boolean).map(|on| !on),
    }
}

#[cfg(not(any(windows, unix)))]
fn read() -> SystemSight {
    SystemSight::default()
}

/// What `command` prints, where it runs and succeeds.
#[cfg(all(unix, not(windows)))]
fn said(command: &[&str]) -> Option<String> {
    let (program, args) = command.split_first()?;
    let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A switch as the system's tools print it.
#[cfg_attr(not(unix), allow(dead_code))]
fn boolean(said: &str) -> Option<bool> {
    match said.trim() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

/// A scale as the system's tools print it (gsettings writes a double plainly or as `double 1.25`).
#[cfg_attr(not(unix), allow(dead_code))]
fn number(said: &str) -> Option<f64> {
    let said = said.trim();
    said.strip_prefix("double ").unwrap_or(said).trim().parse::<f64>().ok().filter(|scale| scale.is_finite() && *scale > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_system_tools_print_is_read_and_anything_else_is_none() {
        assert_eq!(["1\n", "true\n", "0", " false ", "", "yes", "2"].map(boolean), [Some(true), Some(true), Some(false), Some(false), None, None, None]);
        assert_eq!(["1.25\n", "double 1.5", "1", "", "NaN", "-1", "0", "big"].map(number), [Some(1.25), Some(1.5), Some(1.0), None, None, None, None, None]);
    }

    #[test]
    fn the_first_reading_is_answered_once_and_then_only_changes() {
        let (tx, rx) = mpsc::channel();
        let first = SystemSight { high_contrast: Some(true), ..SystemSight::default() };
        let mut host = SystemSettings { first: Some(first), changes: Some(rx) };
        assert_eq!(host.poll(), Some(first));
        assert_eq!(host.poll(), None);
        let later = SystemSight { text_scale: Some(1.5), ..SystemSight::default() };
        tx.send(first).unwrap();
        tx.send(later).unwrap();
        assert_eq!((host.poll(), host.poll()), (Some(later), None), "only the latest matters");
    }

    #[test]
    fn reading_the_system_never_fails() {
        let sight = read();
        assert!(sight.text_scale.is_none_or(|scale| scale.is_finite() && scale > 0.0));
    }
}
