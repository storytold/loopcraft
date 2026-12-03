//! Nightly-v1 bootstrap powered by `craft-nightly`. Selected before logging, updates, fonts or
//! saved state. Stable launches retain their original arguments and directory policy. Direct
//! nightly launches self-isolate into `craft_nightly::canonical_profile_root("loopcraft")`.

use std::ffi::OsString;

pub use craft_nightly::{BuildFlavor, Launch, Profile, ProfileError, StartupOptions};

/// Returns the active process-wide launch profile (defaulting to [`Profile::Stable`] before
/// initialization, such as in unit tests).
#[allow(dead_code)]
pub fn current() -> &'static Profile {
    craft_nightly::current().unwrap_or(&Profile::Stable)
}

/// Parses startup arguments for `flavor`, validates and prepares the isolated profile root when
/// running as [`BuildFlavor::NightlyV1`], and installs the resolved [`Profile`] process-wide.
/// Version queries return without touching the filesystem or installing a profile.
pub fn prepare_launch(flavor: BuildFlavor, args: impl IntoIterator<Item = OsString>) -> Result<Launch, ProfileError> {
    let spec = crate::profile_root::spec();
    craft_nightly::prepare_launch(flavor, &spec, args, &StartupOptions::default())
}

#[cfg(test)]
pub fn parse_startup(flavor: BuildFlavor, args: impl IntoIterator<Item = OsString>) -> Result<Launch, ProfileError> {
    let spec = crate::profile_root::spec();
    craft_nightly::parse_startup(flavor, &spec, args, &StartupOptions::default())
}

#[cfg(test)]
mod tests {
    use super::{BuildFlavor, Profile, current, parse_startup};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn absolute() -> &'static str {
        if cfg!(windows) { r"C:\NightlyData\profiles\loopcraft" } else { "/nightly-data/profiles/loopcraft" }
    }

    #[test]
    fn stable_arguments_and_directory_policy_are_unchanged() {
        assert_eq!(current(), &Profile::Stable);
        for argv in [args(&[]), args(&["a.loopproj"]), args(&["--", "--launch-profile", "file.loopproj"])] {
            let launch = parse_startup(BuildFlavor::Stable, argv.clone()).unwrap();
            assert_eq!(launch.profile, Profile::Stable);
            assert_eq!(launch.passthrough_args, argv);
            assert!(!launch.has_launcher_separator());
        }
    }

    #[test]
    fn direct_nightly_launch_self_isolates_and_preserves_user_arguments() {
        let expected = craft_nightly::canonical_profile_root(crate::profile_root::APP_ID).unwrap();
        let launch = parse_startup(BuildFlavor::NightlyV1, args(&["beat.loopproj"])).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(expected));
        assert_eq!(launch.passthrough_args, args(&["beat.loopproj"]));
        assert!(!launch.has_launcher_separator());
    }

    #[test]
    fn launcher_arguments_round_trip_without_reinterpreting_file_names() {
        let argv = craft_nightly::launch_arguments(Path::new(absolute()), &args(&["--profile-root", "beat with spaces.loopproj"]));
        let launch = parse_startup(BuildFlavor::NightlyV1, argv).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(PathBuf::from(absolute())));
        assert_eq!(launch.passthrough_args, args(&["--profile-root", "beat with spaces.loopproj"]));
        assert!(launch.has_launcher_separator());
    }

    #[test]
    fn version_queries_are_recognized_for_plain_and_launcher_invocations() {
        let ver = craft_nightly::NIGHTLY_V1_CONTRACT;
        for flag in ["--version", "-V"] {
            assert!(parse_startup(BuildFlavor::NightlyV1, args(&[flag])).unwrap().is_version_query());
            assert!(parse_startup(BuildFlavor::NightlyV1, args(&["--launch-profile", ver, "--profile-root", absolute(), flag])).unwrap().is_version_query());
            assert!(parse_startup(BuildFlavor::NightlyV1, args(&["--profile-root", absolute(), "--launch-profile", ver, flag])).unwrap().is_version_query());
        }
        assert!(!parse_startup(BuildFlavor::NightlyV1, args(&["--", "--version"])).unwrap().is_version_query());
        assert!(!parse_startup(BuildFlavor::NightlyV1, args(&["--version", "beat.loopproj"])).unwrap().is_version_query());
        assert!(!parse_startup(BuildFlavor::NightlyV1, args(&[])).unwrap().is_version_query());
        assert!(parse_startup(BuildFlavor::NightlyV1, args(&["--launch-profile", ver, "--version"])).is_err());
    }
}
