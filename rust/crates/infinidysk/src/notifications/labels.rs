//! The only names that may leave the server in a notification. Raw NZB names, paths
//! and detailed errors stay in History and Health.

use std::borrow::Cow;

use infinidysk_core::format_decimal_bytes;
use infinidysk_queue::{ImportDetails, names};

/// An import's NZB name, or a stand-in when it is unknown or unsafe to show.
pub(crate) fn job_label(name: Option<&str>) -> Cow<'_, str> {
    name.and_then(label)
        .map_or(Cow::Borrowed("Unnamed NZB"), Cow::Owned)
}

/// Skips unexpected paths and names that still carry a password marker.
fn label(value: &str) -> Option<String> {
    if value.len() > names::MAX_NAME
        || value.contains(['/', '\\'])
        || names::has_password_marker(value)
    {
        return None;
    }
    names::sanitize(value)
}

/// `name — category · size · N files`, leaving out what is unknown.
pub(crate) fn import_line(details: &ImportDetails) -> String {
    let mut parts = Vec::new();
    parts.extend(label(&details.category));
    if details.total_bytes > 0 {
        parts.push(format_decimal_bytes(details.total_bytes));
    }
    if let Some(files) = details.files {
        let unit = if files == 1 { "file" } else { "files" };
        parts.push(format!("{files} {unit}"));
    }
    let name = job_label(details.name.as_deref());
    if parts.is_empty() {
        name.into_owned()
    } else {
        format!("{name} — {}", parts.join(" · "))
    }
}

/// A file's name without its folder path.
pub(crate) fn file_label(name: Option<&str>) -> String {
    // A stored POSIX basename; duplicate suffixes can extend a queue name, and migrated
    // files can have literal backslashes.
    match name {
        Some(name)
            if !name.is_empty()
                && name.len() <= 255
                && !name.contains('/')
                && !name.starts_with('\\')
                && !name.contains(":\\")
                && !names::has_password_marker(name) =>
        {
            name.replace(char::is_control, " ")
        }
        _ => "Unnamed file".to_owned(),
    }
}

/// A provider's display name, unless it looks like a connection URL or a pasted
/// `user:password@host`.
pub(crate) fn provider_label(name: &str) -> String {
    let unsafe_name = name.len() > 255
        || name.trim().is_empty()
        || name.trim_start().starts_with(['/', '\\'])
        || name.contains("://")
        || (name.contains(':') && name.contains('@'))
        || names::has_password_marker(name);
    if unsafe_name {
        "(unnamed)".to_owned()
    } else {
        name.trim().replace(char::is_control, " ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details(name: Option<&str>) -> ImportDetails {
        ImportDetails {
            name: name.map(str::to_owned),
            category: "tv".to_owned(),
            total_bytes: 1_200_000_000,
            files: Some(1),
        }
    }

    #[test]
    fn an_import_line_names_the_job_category_size_and_count() {
        assert_eq!(
            import_line(&details(Some("job"))),
            "job — tv · 1.2 GB · 1 file"
        );
        for unsafe_name in [None, Some("a/b"), Some("x password=placeholder")] {
            assert_eq!(
                import_line(&details(unsafe_name)),
                "Unnamed NZB — tv · 1.2 GB · 1 file"
            );
        }
    }

    #[test]
    fn paths_and_credentials_stay_out_of_file_and_provider_names() {
        assert_eq!(file_label(Some("file.mkv")), "file.mkv");
        assert_eq!(file_label(Some("/folder/file.mkv")), "Unnamed file");
        assert_eq!(file_label(None), "Unnamed file");
        assert_eq!(provider_label("Primary / EU"), "Primary / EU");
        for name in [
            "placeholder-user:placeholder-password@example.com",
            "nntps://news.example.com",
            "Primary PASSWORD=placeholder-password",
        ] {
            assert_eq!(provider_label(name), "(unnamed)");
        }
    }
}
