//! AOSP `repo` manifest support: map tree paths to their git project.
//!
//! `.repo/manifest.xml` is a small XML file that may `<include>` other
//! manifests. Projects map a subdirectory to a named repository;
//! `<project name="X">` without `path` lives at `X`.
//!
//! Include layout is decided once at entry and carried through recursion:
//! - Standard repo root layout: when `.repo/manifests` exists as a real
//!   directory inside `.repo`, it is the manifest root. Every include (root
//!   stub and nested manifests) resolves **only** under that manifest root:
//!   `.repo/manifest.xml` containing `<include name="default.xml"/>` resolves
//!   `.repo/manifests/default.xml`, and a nested include `projects.xml` in
//!   `.repo/manifests/layouts/main.xml` resolves `.repo/manifests/projects.xml`.
//!   It never falls back to the including file's directory, so a file under a
//!   subdirectory cannot shadow a manifest-root include and a missing root
//!   include fails closed instead of loading a relative shadow file.
//! - Legacy relative layout (no `.repo/manifests`): includes resolve relative
//!   to the including file's directory (for example `.repo/sub/common.xml`
//!   includes `again.xml` at `.repo/sub/again.xml`).
//! - Layout cannot be guessed when `.repo/manifests` is not a real directory
//!   inside `.repo` or the root manifest escapes `.repo`; those cases fail
//!   explicitly.
//! - Include names must be safe relative paths (no absolute path, `..`,
//!   backslash, colon or NUL). Root manifest, `.repo/manifests` and every
//!   include target must canonicalize inside the `.repo` directory; symlinks
//!   escaping that root are rejected.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;

/// Maximum include nesting.
const MAX_DEPTH: usize = 16;
const MAX_LOCAL_REVISION_BYTES: usize = 1024;

/// Canonical manifest resolution roots for one checkout, decided once at
/// entry and passed unchanged through include recursion.
struct ManifestRoots {
    /// Canonical `.repo` directory; every manifest file must stay inside it.
    repo_root: PathBuf,
    /// Canonical `.repo/manifests` when present: standard layout where every
    /// include resolves only under this manifest root. `None` means legacy
    /// relative layout (includes resolve relative to the including file).
    manifest_root: Option<PathBuf>,
}

/// `.repo` project mapping plus the one supported local-manifest override:
/// `<extend-project name="..." revision="..."/>` for a single existing project.
/// The declared revision is metadata only and never replaces the actual
/// mount HEAD-based identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceProjects {
    /// Normalized workspace-relative mount path -> project name.
    pub projects: HashMap<String, String>,
    /// Project name -> effective local-manifest declared revision override.
    pub revision_overrides: HashMap<String, String>,
}

/// Load `path -> project name` for a checkout, empty if there is no manifest.
pub fn load_projects(root: &Path) -> Result<HashMap<String, String>> {
    Ok(load_workspace_projects(root)?.projects)
}

/// Load project mappings and supported local revision overrides. Main manifest
/// `<project revision=...>` attributes remain ignored as identity declarations;
/// only the documented local-manifest override form is recorded separately.
pub fn load_workspace_projects(root: &Path) -> Result<WorkspaceProjects> {
    let repo_dir = root.join(".repo");
    let manifest = repo_dir.join("manifest.xml");
    if !manifest.is_file() {
        return Ok(WorkspaceProjects::default());
    }
    let repo_root = repo_dir
        .canonicalize()
        .with_context(|| format!("resolve manifest root {}", repo_dir.display()))?;
    let manifest_root = resolve_manifest_root(&repo_root)?;
    let manifest_canon = manifest
        .canonicalize()
        .with_context(|| format!("resolve manifest {}", manifest.display()))?;
    anyhow::ensure!(
        manifest_canon.starts_with(&repo_root),
        "root manifest escapes .repo manifest root"
    );
    anyhow::ensure!(
        manifest_canon.is_file(),
        "root manifest is not a regular file"
    );
    let roots = ManifestRoots {
        repo_root,
        manifest_root,
    };
    let mut projects = HashMap::new();
    let mut visited = HashSet::new();
    parse_manifest(&manifest_canon, 0, &mut visited, &mut projects, &roots)?;
    let revision_overrides = parse_local_manifests(root, &projects)?;
    Ok(WorkspaceProjects {
        projects,
        revision_overrides,
    })
}

fn resolve_manifest_root(repo_root: &Path) -> Result<Option<PathBuf>> {
    let dir = repo_root.join("manifests");
    match dir.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("inspect manifest root {}", dir.display()))
        }
        Ok(_) => {
            let canon = dir
                .canonicalize()
                .with_context(|| format!("resolve manifest root {}", dir.display()))?;
            anyhow::ensure!(
                canon.starts_with(repo_root),
                "manifest root escapes .repo manifest root"
            );
            anyhow::ensure!(canon.is_dir(), "manifest root is not a directory");
            Ok(Some(canon))
        }
    }
}

/// Normalize an include name as a safe relative path under the manifest root.
fn clean_include_name(name: &str) -> Result<String> {
    anyhow::ensure!(!name.is_empty(), "empty manifest include path");
    anyhow::ensure!(
        !name.starts_with('/'),
        "absolute manifest include path is not allowed: {name}"
    );
    anyhow::ensure!(
        !name.contains('\\') && !name.contains(':') && !name.contains('\0'),
        "unsupported characters in manifest include path: {name}"
    );
    let mut parts = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => anyhow::bail!("manifest include path escapes manifest root: {name}"),
            other => parts.push(other),
        }
    }
    anyhow::ensure!(!parts.is_empty(), "empty manifest include path");
    Ok(parts.join("/"))
}

fn resolve_include(name: &str, including_file: &Path, roots: &ManifestRoots) -> Result<PathBuf> {
    let clean = clean_include_name(name)?;
    let candidate = match &roots.manifest_root {
        // Standard layout: always resolve under the manifest root; never
        // fall back to the including file's directory.
        Some(manifest_root) => manifest_root.join(&clean),
        // Legacy layout (no `.repo/manifests`): relative to the including file.
        None => including_file
            .parent()
            .unwrap_or(Path::new("."))
            .join(&clean),
    };
    match candidate.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("manifest include not found: {name}")
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect manifest include {}", candidate.display()))
        }
        Ok(_) => {}
    }
    let canon = candidate
        .canonicalize()
        .with_context(|| format!("resolve manifest include {}", candidate.display()))?;
    anyhow::ensure!(
        canon.starts_with(&roots.repo_root),
        "manifest include escapes .repo manifest root: {name}"
    );
    anyhow::ensure!(
        canon.is_file(),
        "manifest include is not a regular file: {name}"
    );
    Ok(canon)
}

fn parse_local_manifests(
    root: &Path,
    projects: &HashMap<String, String>,
) -> Result<HashMap<String, String>> {
    let dir = root.join(".repo").join("local_manifests");
    if !dir.exists() {
        return Ok(HashMap::new());
    }
    anyhow::ensure!(
        dir.is_dir(),
        "unsupported .repo/local_manifests layout: expected a directory"
    );
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) == Some("xml") {
            files.push(path);
        }
    }
    files.sort();
    let mut mounts_by_name: HashMap<&str, usize> = HashMap::new();
    for name in projects.values() {
        *mounts_by_name.entry(name.as_str()).or_default() += 1;
    }
    let mut overrides = HashMap::new();
    for path in files {
        let display = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("<local manifest>")
            .to_string();
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("read local manifest {display}"))?;
        parse_local_manifest_text(&text, &display, projects, &mounts_by_name, &mut overrides)?;
    }
    Ok(overrides)
}

fn parse_local_manifest_text(
    text: &str,
    display: &str,
    projects: &HashMap<String, String>,
    mounts_by_name: &HashMap<&str, usize>,
    overrides: &mut HashMap<String, String>,
) -> Result<()> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut saw_root = false;
    let mut root_closed = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let tag = e.name().as_ref().to_string();
                if !saw_root {
                    anyhow::ensure!(
                        tag == "manifest",
                        "local manifest {display}: root element must be <manifest>, got <{tag}>"
                    );
                    anyhow::ensure!(
                        e.attributes().next().is_none(),
                        "local manifest {display}: unsupported <manifest> attributes"
                    );
                    saw_root = true;
                } else {
                    anyhow::bail!(
                        "local manifest {display}: unsupported element <{tag}>; only <extend-project name=\"...\" revision=\"...\"/> is supported"
                    );
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = e.name().as_ref().to_string();
                if !saw_root {
                    anyhow::ensure!(
                        tag == "manifest",
                        "local manifest {display}: root element must be <manifest>, got <{tag}>"
                    );
                    anyhow::ensure!(
                        e.attributes().next().is_none(),
                        "local manifest {display}: unsupported <manifest> attributes"
                    );
                    saw_root = true;
                    root_closed = true;
                } else {
                    anyhow::ensure!(
                        !root_closed,
                        "local manifest {display}: element <{tag}> is outside a closed <manifest> root"
                    );
                    anyhow::ensure!(
                        tag == "extend-project",
                        "local manifest {display}: unsupported element <{tag}>; only <extend-project name=\"...\" revision=\"...\"/> is supported"
                    );
                    parse_extend_project(&e, display, projects, mounts_by_name, overrides)?;
                }
            }
            Ok(Event::End(e)) => {
                anyhow::ensure!(
                    saw_root && !root_closed && e.name().as_ref() == "manifest",
                    "local manifest {display}: unsupported local manifest structure"
                );
                root_closed = true;
            }
            Ok(Event::Text(e)) => {
                anyhow::ensure!(
                    e.as_ref().chars().all(|ch| ch.is_ascii_whitespace()),
                    "local manifest {display}: unexpected text content"
                );
            }
            Ok(Event::Comment(_) | Event::PI(_) | Event::Decl(_)) => {}
            Ok(Event::CData(_)) => {
                anyhow::bail!("local manifest {display}: unsupported CDATA content");
            }
            Ok(Event::Eof) => break,
            Ok(_) => {
                anyhow::bail!(
                    "local manifest {display}: unsupported XML construct; only <extend-project name=\"...\" revision=\"...\"/> is supported"
                );
            }
            Err(error) => {
                anyhow::bail!("parse local manifest {display}: {error}");
            }
        }
    }
    anyhow::ensure!(
        saw_root && root_closed,
        "local manifest {display}: expected a closed <manifest> root"
    );
    Ok(())
}

fn parse_extend_project(
    e: &quick_xml::events::BytesStart,
    display: &str,
    projects: &HashMap<String, String>,
    mounts_by_name: &HashMap<&str, usize>,
    overrides: &mut HashMap<String, String>,
) -> Result<()> {
    let mut project_name: Option<String> = None;
    let mut revision: Option<String> = None;
    for attribute in e.attributes() {
        let attribute = attribute
            .with_context(|| format!("local manifest {display}: invalid attribute syntax"))?;
        let key = attribute.key.as_ref().to_string();
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .with_context(|| format!("local manifest {display}: invalid attribute value"))?
            .trim()
            .to_string();
        match key.as_str() {
            "name" if project_name.is_none() => project_name = Some(value),
            "revision" if revision.is_none() => revision = Some(value),
            "name" | "revision" => {
                anyhow::bail!(
                    "local manifest {display}: duplicate <extend-project> attribute {key:?}"
                )
            }
            other => {
                anyhow::bail!(
                    "local manifest {display}: unsupported <extend-project> attribute {other:?}; only name and revision are supported"
                )
            }
        }
    }
    let project_name = project_name
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("local manifest {display}: <extend-project> requires a non-empty name")
        })?;
    let revision = revision.filter(|value| !value.is_empty()).ok_or_else(|| {
        anyhow::anyhow!("local manifest {display}: <extend-project> requires a non-empty revision")
    })?;
    anyhow::ensure!(
        revision.len() <= MAX_LOCAL_REVISION_BYTES
            && !revision.chars().any(char::is_control)
            && !project_name.chars().any(char::is_control),
        "local manifest {display}: invalid override name/revision value"
    );
    let mount_count = mounts_by_name
        .get(project_name.as_str())
        .copied()
        .unwrap_or(0);
    anyhow::ensure!(
        mount_count > 0,
        "local manifest {display}: override targets unknown project {project_name:?}"
    );
    anyhow::ensure!(
        mount_count == 1,
        "local manifest {display}: override for project {project_name:?} is ambiguous across multiple mounts; unsupported"
    );
    anyhow::ensure!(
        projects.values().any(|name| name == &project_name),
        "local manifest {display}: override targets unknown project {project_name:?}"
    );
    anyhow::ensure!(
        !overrides.contains_key(&project_name),
        "local manifest {display}: duplicate local manifest override for project {project_name:?}"
    );
    overrides.insert(project_name, revision);
    Ok(())
}

fn parse_manifest(
    path: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut HashMap<String, String>,
    roots: &ManifestRoots,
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

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.name().as_ref() {
                "include" => {
                    let name = attr(&e, "name")?;
                    let include_path = resolve_include(&name, &canon, roots)?;
                    parse_manifest(&include_path, depth + 1, visited, out, roots)?;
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

/// Normalize and validate an explicit `--mount` selector list against the
/// complete `.repo` manifest mount map (#127). Selectors are workspace-relative
/// mount paths, never project names; duplicates after normalization are
/// rejected as ambiguous rather than silently deduplicated. Returns the sorted
/// effective mount set. Errors always fail closed before capture/staging.
pub fn resolve_manifest_mount_selection(
    projects: &HashMap<String, String>,
    raw_selection: &[String],
) -> Result<Vec<String>> {
    anyhow::ensure!(
        !raw_selection.is_empty(),
        "empty manifest mount selection: provide at least one --mount <workspace-relative-mount-path>; omit --mount to index the full workspace"
    );
    let mut seen = HashSet::new();
    let mut selected = Vec::with_capacity(raw_selection.len());
    for raw in raw_selection {
        anyhow::ensure!(
            !raw.contains('\0'),
            "invalid --mount selector {raw:?}: selector contains NUL"
        );
        let normalized = match clean_project_path(raw) {
            Ok(value) => value,
            Err(error) => {
                anyhow::bail!("invalid --mount selector {raw:?}: {error}")
            }
        };
        if !seen.insert(normalized.clone()) {
            anyhow::bail!(
                "duplicate/ambiguous --mount selector {raw:?}: normalizes to already-selected mount {normalized:?}"
            );
        }
        if !projects.contains_key(&normalized) {
            if projects.is_empty() {
                anyhow::bail!(
                    "unknown manifest mount {normalized:?} in --mount selector {raw:?}: no .repo manifest project mounts are available; selection never falls back to full or single-repo indexing"
                );
            }
            if projects.values().any(|name| name == &normalized) {
                anyhow::bail!(
                    "unknown manifest mount {normalized:?} in --mount selector {raw:?}: matches a project name only; select by workspace-relative mount path, not project name"
                );
            }
            anyhow::bail!(
                "unknown manifest mount {normalized:?} in --mount selector {raw:?}; available mount paths come from the complete .repo manifest"
            );
        }
        selected.push(normalized);
    }
    selected.sort();
    Ok(selected)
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
    fn parses_single_supported_local_manifest_revision_override() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest>
                 <project name="project/one" path="mount-one" revision="declared/main-one"/>
                 <project name="project/two" path="mount-two" revision="declared/main-two"/>
               </manifest>"#,
        );
        write(
            dir.path(),
            ".repo/local_manifests/local.xml",
            r#"<manifest>
                 <extend-project name="project/one" revision="local/override-one"/>
               </manifest>"#,
        );
        let workspace = load_workspace_projects(dir.path()).unwrap();
        assert_eq!(workspace.projects.len(), 2);
        assert_eq!(workspace.projects["mount-one"], "project/one");
        assert_eq!(workspace.projects["mount-two"], "project/two");
        assert_eq!(workspace.revision_overrides.len(), 1);
        assert_eq!(
            workspace
                .revision_overrides
                .get("project/one")
                .map(String::as_str),
            Some("local/override-one")
        );
        assert!(!workspace.revision_overrides.contains_key("project/two"));
        // Main manifest revision declarations remain ignored by load_projects.
        assert_eq!(load_projects(dir.path()).unwrap(), workspace.projects);
    }

    #[test]
    fn rejects_invalid_and_unsupported_local_manifest_overrides() {
        let valid_main = r#"<manifest>
             <project name="project/one" path="mount-one"/>
             <project name="project/two" path="mount-two"/>
           </manifest>"#;
        let cases: Vec<(&str, &str, &str)> = vec![
            (
                "remove-project",
                valid_main,
                r#"<manifest><remove-project name="project/one"/></manifest>"#,
            ),
            (
                "project element",
                valid_main,
                r#"<manifest><project name="project/one" path="mount-one" revision="x"/></manifest>"#,
            ),
            (
                "include element",
                valid_main,
                r#"<manifest><include name="other.xml"/></manifest>"#,
            ),
            (
                "missing revision",
                valid_main,
                r#"<manifest><extend-project name="project/one"/></manifest>"#,
            ),
            (
                "unsupported path attribute",
                valid_main,
                r#"<manifest><extend-project name="project/one" revision="x" path="other"/></manifest>"#,
            ),
            (
                "unknown project",
                valid_main,
                r#"<manifest><extend-project name="missing/project" revision="x"/></manifest>"#,
            ),
            (
                "duplicate override",
                valid_main,
                r#"<manifest>
                     <extend-project name="project/one" revision="x"/>
                     <extend-project name="project/one" revision="y"/>
                   </manifest>"#,
            ),
            (
                "ambiguous duplicate project name",
                r#"<manifest>
                     <project name="shared/project" path="mount-one"/>
                     <project name="shared/project" path="mount-two"/>
                   </manifest>"#,
                r#"<manifest><extend-project name="shared/project" revision="x"/></manifest>"#,
            ),
            (
                "malformed xml",
                valid_main,
                r#"<manifest><extend-project name="project/one" revision="x"></manifest>"#,
            ),
            (
                "empty revision",
                valid_main,
                r#"<manifest><extend-project name="project/one" revision=" "/></manifest>"#,
            ),
            (
                "unexpected nested element",
                valid_main,
                r#"<manifest><manifest/></manifest>"#,
            ),
            (
                "element after closed root",
                valid_main,
                r#"<manifest/><extend-project name="project/one" revision="x"/>"#,
            ),
        ];
        for (label, main, local) in cases {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path(), ".repo/manifest.xml", main);
            write(dir.path(), ".repo/local_manifests/local.xml", local);
            let error = load_workspace_projects(dir.path())
                .err()
                .unwrap_or_else(|| panic!("{label}: expected error"));
            assert!(!error.to_string().is_empty(), "{label}");
            assert!(load_projects(dir.path()).is_err(), "{label}");
        }
        // A valid empty local manifest is accepted with no overrides.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".repo/manifest.xml", valid_main);
        write(
            dir.path(),
            ".repo/local_manifests/local.xml",
            "<manifest><!-- no local overrides --></manifest>",
        );
        assert!(load_workspace_projects(dir.path())
            .unwrap()
            .revision_overrides
            .is_empty());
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

    #[test]
    fn parses_standard_stub_manifest_root_nested_includes_with_root_precedence() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="default.xml"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifests/default.xml",
            r#"<manifest>
                 <include name="sub/common.xml"/>
                 <project name="shared/project" path="mount-one"/>
                 <project name="shared/project" path="mount-two"/>
               </manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifests/sub/common.xml",
            r#"<manifest>
                 <include name="again.xml"/>
                 <include name="root-extra.xml"/>
                 <project name="platform/nested" path="nested"/>
               </manifest>"#,
        );
        // Root manifest-repository files win even when a subdirectory contains
        // same-named shadow files.
        write(
            dir.path(),
            ".repo/manifests/again.xml",
            r#"<manifest><project name="platform/root-again" path="root-again"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifests/sub/again.xml",
            r#"<manifest><project name="platform/shadow-again" path="shadow-again"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifests/root-extra.xml",
            r#"<manifest><project name="platform/root-extra" path="root-extra"/></manifest>"#,
        );
        // Legacy relative file outside .repo/manifests must not be used.
        write(
            dir.path(),
            ".repo/legacy/extra.xml",
            r#"<manifest><project name="platform/legacy-shadow" path="legacy-shadow"/></manifest>"#,
        );

        let projects = load_projects(dir.path()).unwrap();
        assert_eq!(projects.len(), 5);
        assert_eq!(projects["mount-one"], "shared/project");
        assert_eq!(projects["mount-two"], "shared/project");
        assert_eq!(projects["nested"], "platform/nested");
        assert_eq!(projects["root-again"], "platform/root-again");
        assert_eq!(projects["root-extra"], "platform/root-extra");
        assert!(!projects.contains_key("shadow-again"));
        assert!(!projects.contains_key("legacy-shadow"));
        assert_eq!(
            project_entry_for(&projects, "mount-one/src/same.c"),
            Some(("mount-one", "shared/project"))
        );
        assert_eq!(
            project_entry_for(&projects, "mount-two/src/same.c"),
            Some(("mount-two", "shared/project"))
        );
    }

    #[test]
    fn standard_manifest_includes_resolve_only_from_manifest_root_root_only_both_shadow_only() {
        // Fixture shape: .repo/manifest.xml -> .repo/manifests/layouts/main.xml
        // -> include name="projects.xml". Standard mode must look only at
        // .repo/manifests/projects.xml and never .repo/manifests/layouts/projects.xml.
        let cases = [
            ("root_only", true, false, true, true),
            ("both", true, true, true, false),
            ("shadow_only", false, true, false, false),
        ];
        for (label, root_exists, layout_exists, should_ok, expect_root) in cases {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                ".repo/manifest.xml",
                r#"<manifest><include name="layouts/main.xml"/></manifest>"#,
            );
            write(
                dir.path(),
                ".repo/manifests/layouts/main.xml",
                r#"<manifest><include name="projects.xml"/></manifest>"#,
            );
            if root_exists {
                write(
                    dir.path(),
                    ".repo/manifests/projects.xml",
                    r#"<manifest><project name="root/project" path="root-mount"/></manifest>"#,
                );
            }
            if layout_exists {
                write(
                    dir.path(),
                    ".repo/manifests/layouts/projects.xml",
                    r#"<manifest><project name="shadow/project" path="shadow-mount"/></manifest>"#,
                );
            }
            let loaded = load_workspace_projects(dir.path());
            if should_ok {
                let projects = loaded
                    .unwrap_or_else(|error| panic!("{label}: {error:#}"))
                    .projects;
                assert_eq!(projects.len(), 1, "{label}");
                if expect_root {
                    assert_eq!(projects["root-mount"], "root/project", "{label}");
                }
                assert!(!projects.contains_key("shadow-mount"), "{label}");
            } else {
                let error = loaded.expect_err(label);
                assert!(
                    error.to_string().contains("manifest include not found"),
                    "{label}: unexpected error: {error:#}"
                );
            }
        }

        // Standard mode also refuses to fall back to legacy-relative files
        // under `.repo/` when the manifest-root include is missing.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="legacy/extra.xml"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/legacy/extra.xml",
            r#"<manifest><project name="legacy/project" path="legacy-mount"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifests/default.xml",
            r#"<manifest><project name="standard/project" path="standard-mount"/></manifest>"#,
        );
        let error = load_workspace_projects(dir.path())
            .expect_err("legacy relative shadow must not be used in standard mode");
        assert!(
            error.to_string().contains("manifest include not found"),
            "unexpected error: {error:#}"
        );

        // Legacy relative layout (no .repo/manifests) remains supported.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="sub/common.xml"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/sub/common.xml",
            r#"<manifest><include name="again.xml"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/sub/again.xml",
            r#"<manifest><project name="legacy/project" path="legacy-mount"/></manifest>"#,
        );
        let projects = load_projects(dir.path()).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects["legacy-mount"], "legacy/project");
    }

    #[test]
    fn rejects_missing_absolute_escaping_and_unsupported_include_names() {
        for name in [
            "missing.xml",
            "/tmp/outside.xml",
            "../outside.xml",
            "sub/../../outside.xml",
            "sub\\common.xml",
            "C:/outside.xml",
            "./",
        ] {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                "outside.xml",
                r#"<manifest><project name="outside/project" path="outside-mount"/></manifest>"#,
            );
            write(
                dir.path(),
                ".repo/manifest.xml",
                &format!(r#"<manifest><include name="{name}"/></manifest>"#),
            );
            write(
                dir.path(),
                ".repo/manifests/default.xml",
                r#"<manifest><project name="standard/project" path="standard-mount"/></manifest>"#,
            );
            write(
                dir.path(),
                ".repo/sub/common.xml",
                r#"<manifest><project name="inside/project" path="inside-mount"/></manifest>"#,
            );
            assert!(
                load_workspace_projects(dir.path()).is_err(),
                "include name {name:?} must be rejected"
            );
        }
    }

    #[test]
    fn include_depth_limit_is_enforced_in_standard_manifest_layout() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="m0.xml"/></manifest>"#,
        );
        // root depth 0 -> m0 depth 1 -> ... -> m14 depth 15 (allowed).
        for level in 0..14 {
            write(
                dir.path(),
                &format!(".repo/manifests/m{level}.xml"),
                &format!(
                    r#"<manifest><include name="m{}.xml"/></manifest>"#,
                    level + 1
                ),
            );
        }
        write(
            dir.path(),
            ".repo/manifests/m14.xml",
            r#"<manifest><project name="platform/deep-ok" path="deep-ok"/></manifest>"#,
        );
        let projects = load_projects(dir.path()).unwrap();
        assert_eq!(projects["deep-ok"], "platform/deep-ok");

        write(
            dir.path(),
            ".repo/manifests/m14.xml",
            r#"<manifest><include name="m15.xml"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifests/m15.xml",
            r#"<manifest><project name="platform/too-deep" path="too-deep"/></manifest>"#,
        );
        let error = load_projects(dir.path()).expect_err("include depth 16 must fail");
        assert!(
            error
                .to_string()
                .contains("manifest include depth exceeded"),
            "unexpected error: {error:#}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escapes_are_rejected_and_same_file_alias_is_allowed() {
        use std::os::unix::fs::symlink;

        // Include symlink pointing outside .repo.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "outside.xml",
            r#"<manifest><project name="outside/project" path="outside-mount"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="link.xml"/></manifest>"#,
        );
        symlink(
            dir.path().join("outside.xml"),
            dir.path().join(".repo/link.xml"),
        )
        .unwrap();
        let error = load_projects(dir.path()).expect_err("escaping include symlink must fail");
        assert!(
            error.to_string().contains("escapes .repo manifest root"),
            "unexpected error: {error:#}"
        );

        // Standard manifest file symlink pointing outside .repo.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "outside.xml",
            r#"<manifest><project name="outside/project" path="outside-mount"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="default.xml"/></manifest>"#,
        );
        std::fs::create_dir_all(dir.path().join(".repo/manifests")).unwrap();
        symlink(
            dir.path().join("outside.xml"),
            dir.path().join(".repo/manifests/default.xml"),
        )
        .unwrap();
        assert!(load_projects(dir.path()).is_err());

        // .repo/manifests directory symlink pointing outside .repo.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "outside/default.xml",
            r#"<manifest><project name="outside/project" path="outside-mount"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="default.xml"/></manifest>"#,
        );
        symlink(
            dir.path().join("outside"),
            dir.path().join(".repo/manifests"),
        )
        .unwrap();
        assert!(load_projects(dir.path()).is_err());

        // Root manifest symlink pointing outside .repo.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "outside.xml",
            r#"<manifest><project name="outside/project" path="outside-mount"/></manifest>"#,
        );
        std::fs::create_dir_all(dir.path().join(".repo")).unwrap();
        symlink(
            dir.path().join("outside.xml"),
            dir.path().join(".repo/manifest.xml"),
        )
        .unwrap();
        assert!(load_projects(dir.path()).is_err());

        // Standard mode uses only the manifest-root file; a relative-path
        // symlink outside `.repo/manifests` is ignored rather than shadowing it.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="conflict.xml"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/manifests/conflict.xml",
            r#"<manifest><project name="shared/alias" path="alias-mount"/></manifest>"#,
        );
        symlink(
            dir.path().join(".repo/manifests/conflict.xml"),
            dir.path().join(".repo/conflict.xml"),
        )
        .unwrap();
        let projects = load_projects(dir.path()).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects["alias-mount"], "shared/alias");

        // Root manifest symlink into .repo/manifests (standard repo layout) is
        // allowed when its canonical target stays inside .repo.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifests/default.xml",
            r#"<manifest><project name="standard/project" path="standard-mount"/></manifest>"#,
        );
        symlink(
            dir.path().join(".repo/manifests/default.xml"),
            dir.path().join(".repo/manifest.xml"),
        )
        .unwrap();
        let projects = load_projects(dir.path()).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects["standard-mount"], "standard/project");

        // .repo/manifests itself may be a symlink to a real directory inside
        // .repo; the canonical manifest root stays within the authorized root.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".repo/manifest.xml",
            r#"<manifest><include name="default.xml"/></manifest>"#,
        );
        write(
            dir.path(),
            ".repo/real-manifests/default.xml",
            r#"<manifest><project name="symlink/project" path="symlink-mount"/></manifest>"#,
        );
        symlink(
            dir.path().join(".repo/real-manifests"),
            dir.path().join(".repo/manifests"),
        )
        .unwrap();
        let projects = load_projects(dir.path()).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects["symlink-mount"], "symlink/project");
    }
}
