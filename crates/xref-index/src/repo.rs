//! AOSP `repo` manifest support: map tree paths to their git project.
//!
//! `.repo/manifest.xml` is a small XML file that may `<include>` other
//! manifests (paths relative to the including file). Projects map a
//! subdirectory to a named repository; `<project name="X">` without `path`
//! lives at `X`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;

/// Maximum include nesting.
const MAX_DEPTH: usize = 16;

/// Load `path -> project name` for a checkout, empty if there is no manifest.
pub fn load_projects(root: &Path) -> Result<HashMap<String, String>> {
    let manifest = root.join(".repo").join("manifest.xml");
    if !manifest.is_file() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::new();
    let mut visited = HashSet::new();
    parse_manifest(&manifest, 0, &mut visited, &mut out)?;
    Ok(out)
}

fn parse_manifest(
    path: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut HashMap<String, String>,
) -> Result<()> {
    anyhow::ensure!(depth < MAX_DEPTH, "manifest include depth exceeded");
    let canon = path
        .canonicalize()
        .with_context(|| format!("resolve manifest {}", path.display()))?;
    // Cycle and duplicate protection: each manifest is parsed once.
    if !visited.insert(canon.clone()) {
        return Ok(());
    }
    let text = std::fs::read_to_string(&canon)
        .with_context(|| format!("read manifest {}", canon.display()))?;
    let mut reader = Reader::from_str(&text);
    reader.config_mut().trim_text(true);
    let base = canon.parent().unwrap_or(Path::new(".")).to_path_buf();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.name().as_ref() {
                "include" => {
                    let name = attr(&e, "name")?;
                    let include_path = base.join(name);
                    parse_manifest(&include_path, depth + 1, visited, out)?;
                }
                "project" => {
                    let name = match attr(&e, "name") {
                        Ok(n) => n,
                        Err(_) => continue,
                    };
                    let path = match attr(&e, "path") {
                        // repo semantics: no path means the project is at name
                        Err(_) => name.clone(),
                        Ok(p) => p,
                    };
                    // Absolute or escaping paths are rejected: the project
                    // is simply not mapped (the rest of the manifest still is).
                    if let Ok(clean) = clean_project_path(&path) {
                        out.insert(clean, name);
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("parse {}: {e}", path.display()),
            _ => {}
        }
    }
    Ok(())
}

fn attr(e: &quick_xml::events::BytesStart, key: &str) -> Result<String> {
    for a in e.attributes() {
        let a = a?;
        if a.key.as_ref() == key {
            let v = a.normalized_value(quick_xml::XmlVersion::Implicit1_0)?;
            return Ok(v.into_owned());
        }
    }
    anyhow::bail!("missing attribute {key}")
}

/// Normalize a project path; absolute paths and `..` are rejected.
fn clean_project_path(p: &str) -> Result<String> {
    let p = p.replace('\\', "/");
    anyhow::ensure!(
        !p.starts_with('/') && !p.contains(':'),
        "absolute project path: {p}"
    );
    let mut parts: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => anyhow::bail!("project path escapes the tree: {p}"),
            other => parts.push(other),
        }
    }
    anyhow::ensure!(!parts.is_empty(), "empty project path");
    Ok(parts.join("/"))
}

/// Project owning a file path: the longest project path prefix.
/// Returns `(mount, project_name)` so duplicate project names at different
/// mounts stay distinguishable by the caller.
pub fn project_entry_for<'a>(
    projects: &'a HashMap<String, String>,
    file: &str,
) -> Option<(&'a str, &'a str)> {
    let mut best: Option<(&str, &str)> = None;
    for (p, name) in projects {
        if (file == p || file.starts_with(&format!("{p}/")))
            && best.map(|(bp, _)| p.len() > bp.len()).unwrap_or(true)
        {
            best = Some((p, name));
        }
    }
    best
}

/// Project name owning a file path (longest project path prefix).
pub fn project_for<'a>(projects: &'a HashMap<String, String>, file: &str) -> Option<&'a str> {
    project_entry_for(projects, file).map(|(_, n)| n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    #[test]
    fn parses_includes_defaults_and_prefixes() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest>
                 <include name="sub/common.xml"/>
                 <project name="platform/frameworks/base" path="frameworks/base"/>
                 <project name="kernel/common"/>
               </manifest>"#,
        );
        write(
            dir.path(),
            ".repo/sub/common.xml",
            r#"<manifest>
                 <project name="platform/system/core" path="system/core"/>
                 <include name="again.xml"/>
                 <include name="./again.xml"/>
               </manifest>"#,
        );
        write(
            dir.path(),
            ".repo/sub/again.xml",
            r#"<manifest><project name="platform/bionic" path="bionic"/></manifest>"#,
        );
        let projects = load_projects(dir.path()).unwrap();
        assert_eq!(projects["frameworks/base"], "platform/frameworks/base");
        assert_eq!(projects["system/core"], "platform/system/core");
        assert_eq!(projects["bionic"], "platform/bionic");
        // No path: repo semantics put it at its name.
        assert_eq!(projects["kernel/common"], "kernel/common");
        // Longest prefix wins.
        assert_eq!(
            project_for(&projects, "frameworks/base/core/foo.cpp"),
            Some("platform/frameworks/base")
        );
        assert_eq!(project_for(&projects, "unknown/x.c"), None);

        // Duplicate project names at two mounts remain distinguishable by mount.
        let duplicate = HashMap::from([
            ("mount/one".to_string(), "shared/name".to_string()),
            ("mount/two".to_string(), "shared/name".to_string()),
        ]);
        assert_eq!(
            project_entry_for(&duplicate, "mount/one/a.c"),
            Some(("mount/one", "shared/name"))
        );
        assert_eq!(
            project_entry_for(&duplicate, "mount/two/a.c"),
            Some(("mount/two", "shared/name"))
        );
        assert_eq!(project_entry_for(&duplicate, "other/a.c"), None);
    }

    #[test]
    fn rejects_absolute_and_escaping_paths() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest>
                 <project name="a" path="/abs"/>
                 <project name="b" path="../escape"/>
                 <project name="c" path="ok/path"/>
               </manifest>"#,
        );
        let projects = load_projects(dir.path()).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects["ok/path"], "c");
    }

    #[test]
    fn include_cycles_terminate() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="a.xml"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/a.xml",
            r#"<manifest><include name="manifest.xml"/></manifest>"#,
        );
        assert!(load_projects(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn missing_manifest_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_projects(dir.path()).unwrap().is_empty());
    }
}
