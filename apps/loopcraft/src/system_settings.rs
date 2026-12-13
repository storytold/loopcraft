//! The operating system's own accessibility settings: high contrast, text scale and reduced
//! motion, which interface scale, high contrast and reduce motion follow unless the user set them
//! in Settings.
//!
//! - Windows: the contrast theme, Accessibility ▸ Text size and Visual effects ▸ Animation
//!   effects, as the system's view settings report them.
//! - macOS: Accessibility ▸ Display ▸ Increase contrast and Reduce motion (`defaults`). macOS has
//!   no text size for every app, so the interface scale stays as it comes there.
//! - Linux and the BSDs: what the desktop tells the Settings portal (contrast, reduced motion),
//!   else the active desktop's own: KDE's animation speed; Cinnamon's high-contrast theme, text
//!   scaling factor and desktop effects; GNOME's (and the desktops built on it) high-contrast
//!   switch, text scaling factor and animations.
//!
//! The settings are read on a thread of its own, as the window opens and every few seconds
//! after; a change is handed over a channel and wakes the window, so the interface thread never
//! waits on the system (or on a tool of it that hangs).

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use loopcraft_ui_egui::{SystemSettingsHost, SystemSight};

/// How often the settings are read again.
const EVERY: Duration = Duration::from_secs(3);

pub struct SystemSettings {
    /// What the settings said, each time they changed; none where the thread could not be started.
    changes: Option<Receiver<SystemSight>>,
}

impl SystemSettings {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let watching = std::thread::Builder::new().name("system settings".into()).spawn(move || {
            let mut last = None;
            loop {
                let now = read();
                if last != Some(now) {
                    // The app is gone: so is the reason to look.
                    if tx.send(now).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    last = Some(now);
                }
                std::thread::sleep(EVERY);
            }
        });
        SystemSettings { changes: watching.is_ok().then_some(rx) }
    }
}

impl SystemSettingsHost for SystemSettings {
    fn poll(&mut self) -> Option<SystemSight> {
        // Only the latest matters.
        self.changes.as_ref().and_then(|changes| changes.try_iter().last())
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
    desktop(&std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(), said)
}

#[cfg(not(any(windows, unix)))]
fn read() -> SystemSight {
    SystemSight::default()
}

/// The settings of a Linux or BSD desktop called `current` (as `XDG_CURRENT_DESKTOP` names it),
/// asking its tools through `run`: the Settings portal first (desktop-neutral; it says only what
/// it has a preference for), then the desktop's own. GNOME's schemas are asked only on GNOME and
/// the desktops built on it, where they are the desktop's settings.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn desktop(current: &str, run: impl Fn(&[&str]) -> Option<String>) -> SystemSight {
    let read = |namespace: &str, key: &str| {
        let args = ["gdbus", "call", "--session", "--timeout", "2", "--dest", "org.freedesktop.portal.Desktop"];
        let call = ["--object-path", "/org/freedesktop/portal/desktop", "--method", "org.freedesktop.portal.Settings.ReadOne", namespace, key];
        run(&[&args[..], &call[..]].concat())
    };
    // 1 is "more contrast" or "reduced motion"; 0 is no preference, which says nothing.
    let portal = |key: &str| read("org.freedesktop.appearance", key).as_deref().and_then(portal_uint).filter(|value| *value == 1).map(|_| true);
    let names: Vec<String> = current.split(':').map(str::to_ascii_lowercase).collect();
    let is = |any: &[&str]| names.iter().any(|name| any.contains(&name.as_str()));
    let gnome = is(&["gnome", "unity", "budgie", "pantheon", "ubuntu"]);
    // Linux Mint names its session X-Cinnamon; Cinnamon keeps its own schemas.
    let cinnamon = is(&["cinnamon", "x-cinnamon"]);
    let gsettings = |schema: &str, key: &str| if gnome { run(&["gsettings", "get", schema, key]) } else { None };
    let cinnamon_settings = |schema: &str, key: &str| if cinnamon { run(&["gsettings", "get", schema, key]) } else { None };
    // Cinnamon's high contrast is its high-contrast theme (gsettings prints the name quoted).
    let cinnamon_contrast = || cinnamon_settings("org.cinnamon.desktop.interface", "gtk-theme").map(|theme| theme.contains("HighContrast"));
    // KDE switches animations off by making them take no time.
    let kde_motion = || {
        if !is(&["kde"]) {
            return None;
        }
        let key = ["--file", "kdeglobals", "--group", "KDE", "--key", "AnimationDurationFactor"];
        let factor = run(&[&["kreadconfig6"][..], &key[..]].concat()).or_else(|| run(&[&["kreadconfig5"][..], &key[..]].concat()))?;
        // Unset (printed as nothing) is the default speed.
        Some(factor.trim().parse::<f64>().is_ok_and(|factor| factor == 0.0))
    };
    // The text size the desktop's portal passes on from its own settings: in a sandbox (the
    // Flatpak) gsettings reads the sandbox's defaults, not the desktop's.
    let portal_scale = || {
        let namespaces: &[&str] = match (cinnamon, gnome) {
            (true, _) => &["org.cinnamon.desktop.interface", "org.gnome.desktop.interface"],
            (false, true) => &["org.gnome.desktop.interface"],
            _ => &[],
        };
        namespaces.iter().find_map(|namespace| read(namespace, "text-scaling-factor").as_deref().and_then(portal_number))
    };
    SystemSight {
        high_contrast: portal("contrast")
            .or_else(cinnamon_contrast)
            .or_else(|| gsettings("org.gnome.desktop.a11y.interface", "high-contrast").as_deref().and_then(boolean)),
        text_scale: portal_scale().or_else(|| {
            cinnamon_settings("org.cinnamon.desktop.interface", "text-scaling-factor")
                .or_else(|| gsettings("org.gnome.desktop.interface", "text-scaling-factor"))
                .as_deref()
                .and_then(number)
        }),
        reduce_motion: portal("reduced-motion")
            .or_else(kde_motion)
            // Cinnamon: desktop effects and window animations off.
            .or_else(|| cinnamon_settings("org.cinnamon", "desktop-effects").as_deref().and_then(boolean).map(|on| !on))
            .or_else(|| gsettings("org.gnome.desktop.interface", "enable-animations").as_deref().and_then(boolean).map(|on| !on)),
    }
}

/// What `command` prints, where it runs and succeeds.
#[cfg(unix)]
fn said(command: &[&str]) -> Option<String> {
    let (program, args) = command.split_first()?;
    let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A switch as the system's tools print it.
#[cfg(any(test, unix))]
fn boolean(said: &str) -> Option<bool> {
    match said.trim() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

/// A scale as the system's tools print it (gsettings writes a double plainly or as `double 1.25`).
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn number(said: &str) -> Option<f64> {
    let said = said.trim();
    said.strip_prefix("double ").unwrap_or(said).trim().parse::<f64>().ok().filter(|scale| scale.is_finite() && *scale > 0.0)
}

/// The scale in a portal's answer as gdbus prints it: `(<1.25>,)`, `(<<1.25>>,)` or with its type
/// (`<double 1.25>`).
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn portal_number(said: &str) -> Option<f64> {
    let inner = &said[said.rfind('<')? + 1..];
    number(&inner[..inner.find('>')?])
}

/// The number in a portal's answer as gdbus prints it: `(<uint32 1>,)`, or `(<<uint32 1>>,)`.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn portal_uint(said: &str) -> Option<u32> {
    let after = &said[said.find("uint32 ")? + "uint32 ".len()..];
    after.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_system_tools_print_is_read_and_anything_else_is_none() {
        assert_eq!(["1\n", "true\n", "0", " false ", "", "yes", "2"].map(boolean), [Some(true), Some(true), Some(false), Some(false), None, None, None]);
        assert_eq!(["1.25\n", "double 1.5", "1", "", "NaN", "-1", "0", "big"].map(number), [Some(1.25), Some(1.5), Some(1.0), None, None, None, None, None]);
        assert_eq!(["(<uint32 1>,)\n", "(<<uint32 0>>,)", "()", "Error: no such key"].map(portal_uint), [Some(1), Some(0), None, None]);
        assert_eq!(["(<1.25>,)\n", "(<<1.5>>,)", "(<double 2.0>,)", "()", "(<0.0>,)"].map(portal_number), [Some(1.25), Some(1.5), Some(2.0), None, None]);
    }

    /// A desktop whose tools answer from `known` (a command's words joined by spaces); anything
    /// else is a tool that is not there. Every call is noted.
    fn answers(known: &[(&str, &str)], asked: &std::cell::RefCell<Vec<String>>) -> impl Fn(&[&str]) -> Option<String> {
        let known: Vec<(String, String)> = known.iter().map(|(command, out)| (command.to_string(), out.to_string())).collect();
        move |command: &[&str]| {
            let command = command.join(" ");
            asked.borrow_mut().push(command.clone());
            known.iter().find(|(asked, _)| command.ends_with(asked.as_str()) || *asked == command).map(|(_, out)| out.clone())
        }
    }

    #[test]
    fn a_desktop_without_gnome_is_read_from_the_portal_and_its_own_settings() {
        let asked = std::cell::RefCell::new(Vec::new());
        // Plasma: the portal says more contrast; animations are off in KDE's own settings.
        let plasma =
            [("org.freedesktop.appearance contrast", "(<uint32 1>,)"), ("kreadconfig6 --file kdeglobals --group KDE --key AnimationDurationFactor", "0\n")];
        let sight = desktop("KDE", answers(&plasma, &asked));
        assert_eq!(sight, SystemSight { high_contrast: Some(true), text_scale: None, reduce_motion: Some(true) });
        assert!(asked.borrow().iter().all(|command| !command.starts_with("gsettings")), "GNOME is not asked off GNOME: {:?}", asked.borrow());
        // Animations at their speed, and a portal with no preference, say off and nothing.
        let normal =
            [("org.freedesktop.appearance contrast", "(<uint32 0>,)"), ("kreadconfig6 --file kdeglobals --group KDE --key AnimationDurationFactor", "1\n")];
        assert_eq!(desktop("KDE", answers(&normal, &asked)), SystemSight { high_contrast: None, text_scale: None, reduce_motion: Some(false) });
        // Nothing installed at all: nothing known.
        assert_eq!(desktop("XFCE", answers(&[], &asked)), SystemSight::default());
    }

    #[test]
    fn cinnamon_is_read_from_its_own_schemas_under_either_session_name() {
        let asked = std::cell::RefCell::new(Vec::new());
        // Linux Mint: no GNOME schemas, no portal preference; a larger text size, the high-contrast
        // theme and the desktop effects off.
        let mint = [
            ("gsettings get org.cinnamon.desktop.interface text-scaling-factor", "1.3\n"),
            ("gsettings get org.cinnamon.desktop.interface gtk-theme", "'HighContrast'\n"),
            ("gsettings get org.cinnamon desktop-effects", "false\n"),
        ];
        for session in ["X-Cinnamon", "Cinnamon"] {
            asked.borrow_mut().clear();
            assert_eq!(
                desktop(session, answers(&mint, &asked)),
                SystemSight { high_contrast: Some(true), text_scale: Some(1.3), reduce_motion: Some(true) },
                "{session}"
            );
            assert!(asked.borrow().iter().all(|command| !command.starts_with("gsettings get org.gnome")), "{session}: {:?}", asked.borrow());
        }
        // The everyday theme, effects on.
        let plain = [("gsettings get org.cinnamon.desktop.interface gtk-theme", "'Mint-Y'\n"), ("gsettings get org.cinnamon desktop-effects", "true\n")];
        assert_eq!(desktop("X-Cinnamon", answers(&plain, &asked)), SystemSight { high_contrast: Some(false), text_scale: None, reduce_motion: Some(false) });
    }

    #[test]
    fn in_a_sandbox_the_text_size_is_the_one_the_portal_passes_on() {
        let asked = std::cell::RefCell::new(Vec::new());
        // The Flatpak: gsettings answers the sandbox's own default; the portal, the desktop's.
        let gnome = [
            ("ReadOne org.gnome.desktop.interface text-scaling-factor", "(<<1.5>>,)\n"),
            ("gsettings get org.gnome.desktop.interface text-scaling-factor", "1.0\n"),
        ];
        assert_eq!(desktop("GNOME", answers(&gnome, &asked)).text_scale, Some(1.5));
        let mint = [
            ("ReadOne org.cinnamon.desktop.interface text-scaling-factor", "(<1.2>,)\n"),
            ("gsettings get org.cinnamon.desktop.interface text-scaling-factor", "1.0\n"),
        ];
        assert_eq!(desktop("X-Cinnamon", answers(&mint, &asked)).text_scale, Some(1.2));
        // A Cinnamon portal that passes on only GNOME's namespace.
        let mint = [("ReadOne org.gnome.desktop.interface text-scaling-factor", "(<1.4>,)\n")];
        assert_eq!(desktop("X-Cinnamon", answers(&mint, &asked)).text_scale, Some(1.4));
        // Off GNOME and Cinnamon the portal is not asked for a text size.
        asked.borrow_mut().clear();
        assert_eq!(desktop("KDE", answers(&gnome, &asked)).text_scale, None);
        assert!(asked.borrow().iter().all(|command| !command.contains("text-scaling-factor")), "{:?}", asked.borrow());
    }

    #[test]
    fn gnome_is_read_from_its_schemas_where_the_portal_has_no_preference() {
        let asked = std::cell::RefCell::new(Vec::new());
        let gnome = [
            ("gsettings get org.gnome.desktop.a11y.interface high-contrast", "true\n"),
            ("gsettings get org.gnome.desktop.interface text-scaling-factor", "1.25\n"),
            ("gsettings get org.gnome.desktop.interface enable-animations", "false\n"),
        ];
        let sight = desktop("ubuntu:GNOME", answers(&gnome, &asked));
        assert_eq!(sight, SystemSight { high_contrast: Some(true), text_scale: Some(1.25), reduce_motion: Some(true) });
        // The portal's preference comes first.
        let portal =
            [("org.freedesktop.appearance reduced-motion", "(<uint32 1>,)"), ("gsettings get org.gnome.desktop.interface enable-animations", "true\n")];
        assert_eq!(desktop("GNOME", answers(&portal, &asked)).reduce_motion, Some(true));
    }

    #[test]
    fn only_the_latest_change_is_answered_then_nothing() {
        let (tx, rx) = mpsc::channel();
        let mut host = SystemSettings { changes: Some(rx) };
        assert_eq!(host.poll(), None, "nothing read yet");
        let (first, later) =
            (SystemSight { high_contrast: Some(true), ..SystemSight::default() }, SystemSight { text_scale: Some(1.5), ..SystemSight::default() });
        tx.send(first).unwrap();
        tx.send(later).unwrap();
        assert_eq!((host.poll(), host.poll()), (Some(later), None));
    }

    #[test]
    fn reading_the_system_never_fails() {
        let sight = read();
        assert!(sight.text_scale.is_none_or(|scale| scale.is_finite() && scale > 0.0));
    }
}
