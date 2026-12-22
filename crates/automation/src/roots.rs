//! The folders automation may read and write.
//!
//! `loopcraft-cli mcp --automation-read-root <dir> --automation-write-root <dir>` confines the
//! files an agent's tools reach (AGENTS.md rule 18), with the names and wording the other Craft
//! apps use. [`AutomationRoots`] holds the two folders. Every path a tool reads is checked with
//! [`Access::Read`] and every path it writes with [`Access::Write`] before the tool runs:
//!
//! - The path is made absolute against the working directory, then followed the way the file
//!   system reads it, one name at a time from the top, its links followed. A name is looked up
//!   only while the folder it is in is the root, inside it, or one of the root's own parent
//!   folders: a path that leaves those is refused before anything beyond is touched (looking up
//!   `/net/<host>` mounts it), and every such refusal reads the same, so it can't tell what exists
//!   out there. Inside the root, a name that doesn't exist yet ends the walk and the rest is taken
//!   as plain names (`..` below a missing folder is refused, and so is a link that leads nowhere).
//! - A path on another network share or in a device namespace (`\\host\share`, `\\.\pipe\x`)
//!   than the root's is refused by name, before anything is resolved: resolving it would contact
//!   the host.
//! - The result must lie inside the root, compared by whole canonical components (`/work2` isn't
//!   inside `/work`), with the drive letter compared without regard to case on Windows.
//! - Read and write access are separate: a root given alone grants only its own kind of access.
//!
//! The server does not start without both roots. A path is checked, then opened: a process that can change the
//! folders in between (swapping in a link) can still win that race. The roots keep an agent to the
//! files it was given; they don't guard against other programs on the computer.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Read access or write access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// The folders automation may read and write.
#[derive(Debug)]
pub struct AutomationRoots {
    read: Root,
    write: Root,
}

#[derive(Debug)]
struct Root {
    /// The folder made absolute, links followed: what paths are compared with.
    resolved: PathBuf,
    /// The same without Windows' `\\?\` prefix, for people.
    shown: PathBuf,
}

impl Root {
    /// The folder at `path`, which must exist.
    fn open(path: &Path, access: Access) -> Result<Self, String> {
        let kind = match access {
            Access::Read => "read",
            Access::Write => "write",
        };
        let resolved = std::fs::canonicalize(path)
            .and_then(|p| if p.is_dir() { Ok(p) } else { Err(std::io::ErrorKind::NotADirectory.into()) })
            .map_err(|e| format!("cannot open the automation {kind} root `{}`: {e}", path.display()))?;
        Ok(Self { shown: plain(resolved.clone()), resolved })
    }
}

impl AutomationRoots {
    /// The roots `read` and `write`, which must be existing folders.
    pub fn new(read: &Path, write: &Path) -> Result<Arc<Self>, String> {
        let read = Root::open(read, Access::Read)?;
        let write = Root::open(write, Access::Write)?;
        Ok(Arc::new(Self { read, write }))
    }

    /// The read root, absolute with its links followed.
    pub fn read_root(&self) -> &Path {
        &self.read.shown
    }

    /// The write root, absolute with its links followed.
    pub fn write_root(&self) -> &Path {
        &self.write.shown
    }

    /// May the file or folder at `path` be read (or written)? `Err` says why not.
    pub fn check(&self, path: &str, access: Access) -> Result<(), String> {
        self.check_path(path, Path::new(path), access)
    }

    /// [`check`](Self::check) for a path that was already put together from `shown` (the way the
    /// caller wrote it, which is what refusals quote).
    pub fn check_path(&self, shown: &str, target: &Path, access: Access) -> Result<(), String> {
        let Root { resolved: folder, shown: root_shown } = match access {
            Access::Read => &self.read,
            Access::Write => &self.write,
        };
        match follow(shown, &absolute(shown, target)?, folder) {
            Toward::Inside => return Ok(()),
            Toward::Refused(why) => return Err(why),
            Toward::Outside => {}
        }
        let root = root_shown.display();
        match access {
            Access::Read => Err(format!("automation path rejected: outside the read root {root}: {shown}")),
            Access::Write => Err(format!("automation path rejected: outside the write root {root}: {shown}")),
        }
    }
}

/// `path` without Windows' `\\?\` prefix (which `canonicalize` adds), for people to read.
fn plain(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

/// `path` made absolute against the working directory, by name: nothing on disk is read.
fn absolute(shown: &str, path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("automation path rejected: path is empty".into());
    }
    // Checked as given: making `…\NUL` absolute gives the device path `\\.\NUL` on Windows.
    if cfg!(windows) && path.components().any(|c| matches!(c, Component::Normal(n) if is_device_name(&n.to_string_lossy()))) {
        return Err(format!("automation path rejected: reserved device names are not allowed: {shown}"));
    }
    std::path::absolute(path).map_err(|e| format!("automation path rejected: cannot resolve {shown}: {e}"))
}

/// Where a followed path ends up.
pub(crate) enum Toward {
    /// Inside the root, with its links followed (a missing tail taken as names).
    Inside,
    /// Anywhere else. Said the same way whatever is out there.
    Outside,
    /// Inside the root, but it can't be followed, and why.
    Refused(String),
}

/// Follow the absolute `path` the way the file system reads it, one name at a time from the top,
/// looking a name up only while the folder it is in is `root`, inside it, or one of `root`'s own
/// parent folders (all with their links followed already, so `..` means what it means to the file
/// system).
pub(crate) fn follow(shown: &str, path: &Path, root: &Path) -> Toward {
    follow_with(shown, path, root, |p| std::fs::canonicalize(p))
}

/// How many times [`follow`] looks up a name that keeps turning up between its looks.
const LOOKS: u32 = 3;

/// [`follow`], resolving each name with `canonicalize` (a test stands in for the file system).
fn follow_with(shown: &str, path: &Path, root: &Path, canonicalize: impl Fn(&Path) -> std::io::Result<PathBuf>) -> Toward {
    // Another network share or a device is refused by name, even looking it up would contact the
    // host.
    if foreign_share(path, root) {
        return Toward::Outside;
    }
    let near = |at: &Path| inside(at, root) || inside(root, at);
    let mut parts = path.components().peekable();
    let top: PathBuf = std::iter::from_fn(|| parts.next_if(|c| matches!(c, Component::Prefix(_) | Component::RootDir))).collect();
    let mut at = match std::fs::canonicalize(&top) {
        Ok(at) if near(&at) => at,
        _ => return Toward::Outside,
    };
    while let Some(part) = parts.next() {
        let name = match part {
            Component::Normal(name) => name,
            Component::CurDir => continue,
            Component::ParentDir => {
                at.pop();
                continue;
            }
            Component::Prefix(_) | Component::RootDir => return Toward::Outside,
        };
        let next = at.join(name);
        let mut looks = 0;
        let found = loop {
            looks += 1;
            match canonicalize(&next) {
                Ok(found) => break found,
                // Not even there yet: only inside the root does it matter why.
                Err(_) if !inside(&at, root) => return Toward::Outside,
                Err(e) => match std::fs::symlink_metadata(&next) {
                    Ok(m) if m.file_type().is_symlink() => {
                        return Toward::Refused(format!("automation path rejected: a link that leads nowhere: {shown}"));
                    }
                    // Missing a moment ago and there now, not a link: another run made it in between
                    // (concurrent calls into one new folder). Look it up again; what that
                    // finds is held to the root like any other name.
                    Ok(_) if e.kind() == std::io::ErrorKind::NotFound && looks < LOOKS => {}
                    // There, yet its real path can't be had (no permission): nothing to compare.
                    Ok(_) => return Toward::Refused(format!("automation path rejected: cannot resolve {shown}: {e}")),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if parts.any(|part| !matches!(part, Component::Normal(_) | Component::CurDir)) {
                            return Toward::Refused(format!("automation path rejected: parent traversal below a folder that doesn't exist: {shown}"));
                        }
                        return Toward::Inside;
                    }
                    Err(e) => return Toward::Refused(format!("automation path rejected: cannot resolve {shown}: {e}")),
                },
            }
        };
        if !near(&found) {
            return Toward::Outside;
        }
        at = found;
    }
    if inside(&at, root) { Toward::Inside } else { Toward::Outside }
}

/// Is `path` (resolved) `root` or inside it, component by component (the drive letter without
/// regard to case on Windows)?
fn inside(path: &Path, root: &Path) -> bool {
    let mut path = path.components();
    root.components().all(|r| path.next().is_some_and(|p| same_component(p, r)))
}

fn same_component(a: Component, b: Component) -> bool {
    use std::path::Prefix;
    if a == b {
        return true;
    }
    match (a, b) {
        (Component::Prefix(a), Component::Prefix(b)) => match (a.kind(), b.kind()) {
            (Prefix::Disk(a) | Prefix::VerbatimDisk(a), Prefix::Disk(b) | Prefix::VerbatimDisk(b)) => a.eq_ignore_ascii_case(&b),
            _ => false,
        },
        _ => false,
    }
}

/// Whether `path` names another network share or device namespace than `root` (Windows
/// `\\host\share`, `\\?\UNC\…`, `\\.\…`, `\\?\…`). Those are refused by name: even checking
/// that one exists would contact the host. Drive letters are left to the normal check.
pub(crate) fn foreign_share(path: &Path, root: &Path) -> bool {
    use std::path::Prefix;
    fn share(p: &Path) -> Option<String> {
        let Some(Component::Prefix(prefix)) = p.components().next() else { return None };
        let (kind, a, b) = match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => return None,
            Prefix::UNC(host, share) | Prefix::VerbatimUNC(host, share) => ("unc", host, share),
            Prefix::DeviceNS(name) => ("device", name, std::ffi::OsStr::new("")),
            Prefix::Verbatim(name) => ("verbatim", name, std::ffi::OsStr::new("")),
        };
        Some(format!("{kind}\\{}\\{}", a.to_string_lossy(), b.to_string_lossy()).to_lowercase())
    }
    share(path).is_some_and(|s| share(root).as_ref() != Some(&s))
}

/// A Windows device name (`CON`, `NUL`, `COM1`… also with an extension), which names no file.
fn is_device_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component).trim_end_matches(' ').to_ascii_uppercase();
    let numbered = |prefix: &str| stem.strip_prefix(prefix).is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"));
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT")
}
