// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure helpers for the file name of an attachment the user is about to send.

use crate::uploads;

/// The extension of `name` without the dot, if it has one. A leading dot alone (".bashrc") or a
/// trailing dot ("file.") is not an extension.
pub(crate) fn extension(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    if dot == 0 || dot + 1 == name.len() {
        None
    } else {
        Some(&name[dot + 1..])
    }
}

/// `name` with its extension replaced by `ext` (appended when it has none). "clip.mov" + "mp4" -> "clip.mp4".
pub(crate) fn with_extension(name: &str, ext: &str) -> String {
    let base = match extension(name) {
        Some(_) => &name[..name.rfind('.').unwrap_or(name.len())],
        None => name.trim_end_matches('.'),
    };
    if ext.is_empty() {
        base.to_string()
    } else {
        format!("{base}.{ext}")
    }
}

/// The name to send after the user typed `typed` for a file originally called `original`.
/// - `typed` is trimmed; if empty, the result is `crate::uploads::name(original)`.
/// - If `original` has an extension and `typed`'s extension differs from it (compared
///   case-insensitively, including when `typed` has none), the original extension is appended:
///   "photo" -> "photo.jpg", "photo.final" -> "photo.final.jpg", "Photo.JPG" stays "Photo.JPG".
/// - The result is passed through `crate::uploads::name`.
pub(crate) fn edited(original: &str, typed: &str) -> String {
    let typed = typed.trim();
    if typed.is_empty() {
        return uploads::name(original);
    }
    let mut result = typed.to_string();
    if let Some(original_ext) = extension(original) {
        let same = extension(typed)
            .is_some_and(|ext| ext.to_lowercase() == original_ext.to_lowercase());
        if !same {
            result = format!("{}.{original_ext}", typed.trim_end_matches('.'));
        }
    }
    uploads::name(&result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_basic() {
        assert_eq!(extension("photo.jpg"), Some("jpg"));
        assert_eq!(extension("archive.tar.gz"), Some("gz"));
    }

    #[test]
    fn extension_none_cases() {
        assert_eq!(extension("README"), None);
        assert_eq!(extension(".bashrc"), None);
        assert_eq!(extension("file."), None);
        assert_eq!(extension(""), None);
    }

    #[test]
    fn with_extension_replaces() {
        assert_eq!(with_extension("clip.mov", "mp4"), "clip.mp4");
        assert_eq!(with_extension("archive.tar.gz", "zip"), "archive.tar.zip");
    }

    #[test]
    fn with_extension_appends_when_missing() {
        assert_eq!(with_extension("README", "md"), "README.md");
        assert_eq!(with_extension("file.", "txt"), "file.txt");
        assert_eq!(with_extension(".bashrc", "sh"), ".bashrc.sh");
    }

    #[test]
    fn edited_keeps_typed_name_with_matching_extension() {
        assert_eq!(edited("photo.jpg", "Photo.JPG"), "Photo.JPG");
        assert_eq!(edited("photo.jpg", "holiday.jpg"), "holiday.jpg");
    }

    #[test]
    fn edited_appends_original_extension() {
        assert_eq!(edited("photo.jpg", "photo"), "photo.jpg");
        assert_eq!(edited("photo.jpg", "photo.final"), "photo.final.jpg");
        assert_eq!(edited("photo.jpg", "photo."), "photo.jpg");
    }

    #[test]
    fn edited_empty_or_blank_uses_original_name() {
        assert_eq!(edited("photo.jpg", ""), "photo.jpg");
        assert_eq!(edited("photo.jpg", "   \t "), "photo.jpg");
        assert_eq!(edited("README", ""), "README");
    }

    #[test]
    fn edited_trims_typed() {
        assert_eq!(edited("photo.jpg", "  holiday.jpg  "), "holiday.jpg");
        assert_eq!(edited("photo.jpg", "  holiday  "), "holiday.jpg");
    }

    #[test]
    fn edited_sanitizes_slashes() {
        assert_eq!(edited("notes.txt", "a/b"), "a_b.txt");
        assert_eq!(edited("README", "a/b"), "a_b");
    }

    #[test]
    fn edited_without_original_extension_keeps_typed() {
        assert_eq!(edited("README", "notes"), "notes");
    }
}
