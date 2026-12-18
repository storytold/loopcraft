//! The token a control port (`loopcraft --control <port>`) asks of every request. The app makes a
//! random one as it starts listening and keeps it in a file only the user can read; a client on
//! the same account reads it from there. Another user of the machine, a process running as
//! someone else or a web page can reach the port, but not the file.

use std::io::Write;
use std::path::PathBuf;

/// Where the token of `port` is kept: `control/<port>.token` in the per-user data folder. Not the
/// folder of a profile the app was given: the client knows only the port.
pub fn path(port: u16) -> Option<PathBuf> {
    Some(crate::scope::folder().or_else(crate::autosave::user_dir)?.join("control").join(format!("{port}.token")))
}

/// Keeps `token` as the one of `port`, readable by the user alone (on Unix, a 0600 file in a 0700
/// folder; elsewhere the per-user folder's own rights). A file left by an earlier run is replaced.
/// Rename replaces the file whole, on Windows too.
pub fn write(port: u16, token: &str) -> std::io::Result<PathBuf> {
    let path = path(port).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no per-user data folder"))?;
    let mut file = private_folder(&path)?;
    // Written whole beside it and then renamed over it, so a client reads the old token or the new
    // one, never an empty file; the new file is made with the rights above, not an old one's. Only
    // the app that holds the port (`hold`) writes it, so two never write it at once.
    let new_file = path.with_extension("token.new");
    std::fs::remove_file(&new_file).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })?;
    file.create_new(true).open(&new_file)?.write_all(token.as_bytes())?;
    std::fs::rename(&new_file, &path)?;
    Ok(path)
}

/// Makes the folder `file` goes in, for the user alone (on Unix, 0700, also when it was there
/// already), and the options that write `file` readable by the user alone.
fn private_folder(file: &std::path::Path) -> std::io::Result<std::fs::OpenOptions> {
    let Some(folder) = file.parent() else { return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no folder for the token")) };
    let mut new = std::fs::DirBuilder::new();
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        new.mode(0o700);
        options.mode(0o600);
        new.recursive(true).create(folder)?;
        // A folder made by an earlier version, or by hand, is closed to others too.
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    new.recursive(true).create(folder)?;
    Ok(options)
}

/// Holds `port` for this app until the file it returns is dropped (or the app ends): an app opens
/// a control port only while it holds it, so of two starting at once with the same port only one
/// writes its token, and the other leaves the token of the one that listens alone. `None` when
/// another app holds it.
pub fn hold(port: u16) -> std::io::Result<Option<std::fs::File>> {
    let path = path(port).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no per-user data folder"))?;
    let lock = private_folder(&path)?.create(true).truncate(false).open(path.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// The token of `port`, as the app running with it wrote it.
pub fn read(port: u16) -> std::io::Result<String> {
    let path = path(port).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no per-user data folder"))?;
    let token = std::fs::read_to_string(&path).map_err(|e| std::io::Error::new(e.kind(), format!("cannot read the control token {}: {e}", path.display())))?;
    Ok(token.trim().to_string())
}

/// Whether `given` is `token`, in a time that does not tell how much of it was right.
pub fn matches(token: &str, given: &str) -> bool {
    token.len() == given.len() && token.bytes().zip(given.bytes()).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_kept_for_its_port_and_for_the_user_alone() {
        crate::scope::isolate();
        let at = write(9878, "first").unwrap();
        assert!(at.ends_with("control/9878.token"), "{}", at.display());
        assert_eq!(write(9878, "second").unwrap(), at);
        assert_eq!((read(9878).unwrap(), read(9879).is_err()), ("second".to_string(), true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            let folder = at.parent().unwrap();
            assert_eq!((mode(&at), mode(folder)), (0o600, 0o700));
            // Opened to others by hand: the next run closes it again.
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o644)).unwrap();
            write(9878, "third").unwrap();
            assert_eq!((mode(&at), mode(folder)), (0o600, 0o700));
        }
    }

    #[test]
    fn one_app_at_a_time_holds_a_port() {
        crate::scope::isolate();
        let held = hold(9878).unwrap().unwrap();
        assert!(hold(9878).unwrap().is_none());
        assert!(hold(9879).unwrap().is_some());
        drop(held);
        assert!(hold(9878).unwrap().is_some());
    }

    #[test]
    fn only_the_same_token_matches() {
        assert!(matches("abc123", "abc123"));
        for given in ["", "abc12", "abc124", "abc1234", "ABC123"] {
            assert!(!matches("abc123", given), "{given}");
        }
    }
}
