//! The release a build came from, as the release workflow stamped it in.

/// The release this binary was built from: the tag the release workflow stamped in via
/// `INFINIDYSK_VERSION`, else the `version.txt` fallback for local builds.
pub const VERSION: &str = match option_env!("INFINIDYSK_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => include_str!("../../../version.txt").trim_ascii(),
};
/// The full commit this binary was built from, when the build passed one.
pub const COMMIT: Option<&str> = match option_env!("INFINIDYSK_COMMIT") {
    Some(commit) if !commit.is_empty() => Some(commit),
    _ => None,
};
