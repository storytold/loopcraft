//! How many files the app may have open at once. Plugins run in the app's process and share its
//! limit, and a bridged plugin's helper processes inherit it. The usual soft limit (1024 on Linux
//! and FreeBSD, 256 on macOS) is too low for a big sample library: past it a plugin's `open()`
//! fails, and a plugin that does not expect that can take the app down. [`raise`] lifts the soft
//! limit to the hard one as the app starts, before any plugin loads. Windows has no such limit.

use std::io;

/// Raises the soft open-files limit as far as the system allows. Returns the limit before and
/// after when it was raised, `None` when it already was as high as it can go or the system has
/// no such limit.
pub fn raise() -> io::Result<Option<(u64, u64)>> {
    #[cfg(unix)]
    {
        raise_with(sys::get, sys::cap(), sys::set)
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

/// [`raise`] with how the limits are read and written handed in, and the most the system lets one
/// process open (`cap`, macOS, which refuses a soft limit above it).
#[cfg(any(unix, test))]
fn raise_with(get: impl FnOnce() -> io::Result<(u64, u64)>, cap: Option<u64>, set: impl FnOnce(u64, u64) -> io::Result<()>) -> io::Result<Option<(u64, u64)>> {
    let (soft, hard) = get()?;
    match target(soft, hard, cap) {
        Some(raised) => {
            set(raised, hard)?;
            Ok(Some((soft, raised)))
        }
        None => Ok(None),
    }
}

/// The soft limit to ask for: the hard limit, no higher than `cap`. `None` when that is no higher
/// than the soft limit already is (a limit is never lowered).
#[cfg(any(unix, test))]
fn target(soft: u64, hard: u64, cap: Option<u64>) -> Option<u64> {
    let wanted = cap.map_or(hard, |cap| hard.min(cap));
    (wanted > soft).then_some(wanted)
}

#[cfg(unix)]
mod sys {
    use std::io;

    // `rlim_t` is unsigned on Linux and macOS and signed on FreeBSD; neither limit is negative.
    #[allow(clippy::unnecessary_cast, clippy::cast_sign_loss)]
    fn wide(value: libc::rlim_t) -> u64 {
        value as u64
    }

    #[allow(clippy::unnecessary_cast, clippy::cast_possible_wrap)]
    fn narrow(value: u64) -> libc::rlim_t {
        value as libc::rlim_t
    }

    pub fn get() -> io::Result<(u64, u64)> {
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: `limit` is a valid `rlimit` the call writes into.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((wide(limit.rlim_cur), wide(limit.rlim_max)))
    }

    /// `soft` is never above `hard`, which came from [`get`], so both fit `rlim_t` again.
    pub fn set(soft: u64, hard: u64) -> io::Result<()> {
        let limit = libc::rlimit { rlim_cur: narrow(soft), rlim_max: narrow(hard) };
        // SAFETY: `limit` is a valid `rlimit` the call only reads.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// macOS refuses a soft limit above the most files one process may open (and the hard limit
    /// is usually unlimited): `kern.maxfilesperproc`, or `OPEN_MAX` when that cannot be read.
    #[cfg(target_os = "macos")]
    pub fn cap() -> Option<u64> {
        const OPEN_MAX: u64 = 10240;
        let mut value: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>();
        // SAFETY: the name is NUL-terminated, and `value` and `size` describe a buffer the call
        // writes at most `size` bytes into.
        let read = unsafe { libc::sysctlbyname(c"kern.maxfilesperproc".as_ptr(), (&raw mut value).cast(), &mut size, std::ptr::null_mut(), 0) };
        match u64::try_from(value) {
            Ok(most) if read == 0 && most > 0 => Some(most),
            _ => Some(OPEN_MAX),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn cap() -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn soft_limit_goes_up_to_the_hard_limit() {
        assert_eq!(target(1024, 524_288, None), Some(524_288));
        assert_eq!(target(1024, u64::MAX, None), Some(u64::MAX));
    }

    #[test]
    fn the_cap_bounds_the_raise() {
        // macOS: 256 soft, unlimited hard, at most 61440 per process.
        assert_eq!(target(256, u64::MAX, Some(61_440)), Some(61_440));
        assert_eq!(target(256, 4096, Some(61_440)), Some(4096));
    }

    #[test]
    fn a_limit_is_never_lowered() {
        assert_eq!(target(4096, 4096, None), None);
        assert_eq!(target(65_536, u64::MAX, Some(10_240)), None);
        assert_eq!(target(10_240, u64::MAX, Some(10_240)), None);
    }

    #[test]
    fn raising_sets_the_new_soft_limit_and_keeps_the_hard_one() {
        let asked = Cell::new(None);
        let raised = raise_with(
            || Ok((1024, 4096)),
            None,
            |soft, hard| {
                asked.set(Some((soft, hard)));
                Ok(())
            },
        );
        assert_eq!(raised.ok(), Some(Some((1024, 4096))));
        assert_eq!(asked.get(), Some((4096, 4096)));
    }

    #[test]
    fn nothing_is_set_when_the_limit_is_already_high_enough() {
        let called = Cell::new(false);
        let raised = raise_with(
            || Ok((4096, 4096)),
            None,
            |_, _| {
                called.set(true);
                Ok(())
            },
        );
        assert_eq!(raised.ok(), Some(None));
        assert!(!called.get());
    }

    #[test]
    fn failures_are_reported_not_fatal() {
        let refused = raise_with(|| Ok((256, u64::MAX)), Some(10_240), |_, _| Err(io::Error::from(io::ErrorKind::InvalidInput)));
        assert!(refused.is_err());
        let unread = raise_with(|| Err(io::Error::from(io::ErrorKind::Other)), None, |_, _| Ok(()));
        assert!(unread.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_real_limit_ends_at_least_as_high_as_it_started() {
        let Ok((before, _)) = sys::get() else { return };
        let _ = raise();
        let Ok((after, hard)) = sys::get() else { return };
        assert!(after >= before);
        assert!(after <= hard);
    }
}
