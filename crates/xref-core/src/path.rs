//! Path normalization shared by indexer and server.
//!
//! All indexed paths are relative to the index root, use '/' separators,
//! contain no '.'/'..' components, and are stored with their original case.
//! Lookup keys are lowercased separately (Windows/macOS file systems are
//! case-insensitive).

use std::path::{Component, Path, PathBuf};

/// Normalize `path` relative to `root`, returning a '/' separated relative path.
///
/// Returns `None` if the path is not under `root`.
pub fn normalize_path(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts: Vec<String> = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            // Prefix / root components should not appear after strip_prefix.
            Component::Prefix(_) | Component::RootDir => return None,
        }
    }
    Some(parts.join("/"))
}

/// Lookup key for a path. Case folding follows the file system convention:
/// case-insensitive on Windows/macOS, case-sensitive elsewhere.
pub fn path_lookup_key(path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

/// Normalize a user-supplied relative path string for lookup.
pub fn clean_rel_path(p: &str) -> Option<String> {
    let p = p.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// Join a relative path onto a root directory.
pub fn join_rel(root: &Path, rel: &str) -> Option<PathBuf> {
    let clean = clean_rel_path(rel)?;
    if clean.is_empty() {
        return Some(root.to_path_buf());
    }
    Some(root.join(clean.replace('/', std::path::MAIN_SEPARATOR_STR)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_relative_paths() {
        let root = Path::new("/src");
        assert_eq!(
            normalize_path(root, Path::new("/src/a/b/c.cpp")),
            Some("a/b/c.cpp".to_string())
        );
        assert_eq!(normalize_path(root, Path::new("/other/a.cpp")), None);
    }

    #[test]
    fn cleans_user_paths() {
        assert_eq!(clean_rel_path("./a//b/../c"), Some("a/c".to_string()));
        assert_eq!(clean_rel_path("a\\b\\c"), Some("a/b/c".to_string()));
        assert_eq!(clean_rel_path("../x"), None);
    }
}
