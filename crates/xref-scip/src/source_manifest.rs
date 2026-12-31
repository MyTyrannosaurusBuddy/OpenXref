//! Optional source manifest that binds a SCIP index to the bytes it was
//! produced from.
//!
//! SCIP has no standard source revision field, and a single commit does not
//! describe multi-repository checkouts. The manifest therefore carries a
//! per-document BLAKE3 hash, keyed by the mapped, normalized workspace path.
//! `revision` is audit metadata only: it never grants confidence by itself.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::de::{self, MapAccess, Visitor};
use serde::Deserialize;

/// Upper bound accepted for a manifest file.
pub const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
/// BLAKE3 is 32 bytes: 64 lowercase hex characters.
const BLAKE3_HEX_LEN: usize = 64;
/// Longest accepted document path.
const MAX_PATH_LEN: usize = 4096;
/// Longest accepted audit revision string.
const MAX_REVISION_LEN: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceManifest {
    /// Opaque audit value (git commit, build id, ...). Not a confidence input.
    pub revision: Option<String>,
    /// Optional digest/description of the build inputs that produced the
    /// index. `exact` requires this evidence; document hashes alone only bind
    /// file bytes, not macros/generated inputs/compiler flags.
    pub build_inputs: Option<String>,
    /// Mapped workspace path -> BLAKE3 hex of the exact file bytes.
    pub documents: HashMap<String, String>,
}

impl SourceManifest {
    /// Expected hash for a mapped workspace path (case-insensitive hex).
    pub fn document_hash(&self, path: &str) -> Option<&str> {
        self.documents.get(path).map(|s| s.as_str())
    }
}

/// Parse and validate a source manifest. Unknown top-level fields are ignored.
pub fn parse_source_manifest(bytes: &[u8]) -> Result<SourceManifest> {
    #[derive(Deserialize)]
    struct Raw {
        format: u32,
        algorithm: String,
        #[serde(default)]
        revision: Option<String>,
        #[serde(default)]
        build_inputs: Option<String>,
        #[serde(default)]
        documents: UniqueDocuments,
    }

    let raw: Raw =
        serde_json::from_slice(bytes).context("parse source manifest (expected JSON)")?;
    if raw.format != 1 {
        bail!("unsupported source manifest format {}", raw.format);
    }
    if raw.algorithm != "blake3" {
        bail!(
            "unsupported source manifest algorithm {:?} (expected \"blake3\")",
            raw.algorithm
        );
    }
    if let Some(rev) = &raw.revision {
        if rev.is_empty() || rev.len() > MAX_REVISION_LEN {
            bail!("source manifest revision must be 1..={MAX_REVISION_LEN} bytes");
        }
    }
    if let Some(inputs) = &raw.build_inputs {
        if inputs.is_empty() || inputs.len() > MAX_REVISION_LEN {
            bail!("source manifest build_inputs must be 1..={MAX_REVISION_LEN} bytes");
        }
    }
    for (path, hash) in &raw.documents.0 {
        if !valid_workspace_path(path) {
            bail!("source manifest path is not a normalized relative path: {path:?}");
        }
        if hash.len() != BLAKE3_HEX_LEN || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("source manifest hash for {path:?} is not 64 hex characters");
        }
    }
    Ok(SourceManifest {
        revision: raw.revision,
        build_inputs: raw.build_inputs,
        documents: raw.documents.0,
    })
}

/// Load a manifest from disk with a hard size limit. Any I/O or format error
/// is reported: callers decide when a missing default manifest is acceptable.
pub fn load_source_manifest(path: &Path) -> Result<SourceManifest> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("stat source manifest {}", path.display()))?;
    if meta.len() > MAX_MANIFEST_BYTES {
        bail!(
            "source manifest {} is {} bytes (limit {})",
            path.display(),
            meta.len(),
            MAX_MANIFEST_BYTES
        );
    }
    let bytes =
        std::fs::read(path).with_context(|| format!("read source manifest {}", path.display()))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        bail!(
            "source manifest {} grew past the {} byte limit while reading",
            path.display(),
            MAX_MANIFEST_BYTES
        );
    }
    parse_source_manifest(&bytes).with_context(|| format!("source manifest {}", path.display()))
}

/// A document path in the manifest is already relative to the snapshot root:
/// no absolute paths, drive letters, backslashes, NUL, empty, `.` or `..`
/// segments.
fn valid_workspace_path(p: &str) -> bool {
    if p.is_empty() || p.len() > MAX_PATH_LEN || p.contains('\\') || p.contains('\0') {
        return false;
    }
    if p.starts_with('/') {
        return false;
    }
    let bytes = p.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    !p.split('/').any(|s| s.is_empty() || s == "." || s == "..")
}

/// Documents map that rejects duplicate keys instead of last-wins.
#[derive(Default)]
struct UniqueDocuments(HashMap<String, String>);

impl<'de> Deserialize<'de> for UniqueDocuments {
    fn deserialize<D>(d: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = UniqueDocuments;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object of document path -> blake3 hex")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out: HashMap<String, String> = HashMap::new();
                while let Some((k, v)) = map.next_entry::<String, String>()? {
                    if out.insert(k.clone(), v).is_some() {
                        return Err(de::Error::custom(format!(
                            "duplicate source manifest document {k:?}"
                        )));
                    }
                }
                Ok(UniqueDocuments(out))
            }
        }
        d.deserialize_map(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> String {
        let h = "a".repeat(64);
        format!(
            r#"{{"format":1,"algorithm":"blake3","revision":"abc123","documents":{{"src/a.c":"{h}"}}}}"#
        )
    }

    #[test]
    fn parses_and_indexes_documents() {
        let m = parse_source_manifest(valid().as_bytes()).unwrap();
        assert_eq!(m.revision.as_deref(), Some("abc123"));
        assert_eq!(m.document_hash("src/a.c"), Some("a".repeat(64).as_str()));
        assert_eq!(m.document_hash("src/b.c"), None);
    }

    #[test]
    fn rejects_non_normalized_paths() {
        let hash = "a".repeat(64);
        for bad in [
            "/abs/a.c", "C:/a.c", "a\\b.c", "a/../b.c", "a//b.c", "./a.c", "a/./b.c", "",
        ] {
            let body = serde_json::json!({
                "format": 1, "algorithm": "blake3",
                "documents": { bad: hash.clone() }
            });
            assert!(
                parse_source_manifest(body.to_string().as_bytes()).is_err(),
                "path {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn rejects_bad_hex_and_header_values() {
        for bad_hash in ["abc", &"zz".repeat(32)] {
            let body = serde_json::json!({
                "format": 1, "algorithm": "blake3",
                "documents": { "src/a.c": bad_hash }
            });
            assert!(parse_source_manifest(body.to_string().as_bytes()).is_err());
        }
        for (key, value) in [
            ("format", serde_json::json!(2)),
            ("algorithm", serde_json::json!("sha256")),
        ] {
            let mut v: serde_json::Value = serde_json::from_str(&valid()).unwrap();
            v[key] = value;
            assert!(parse_source_manifest(v.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn rejects_duplicate_documents() {
        let h = "a".repeat(64);
        let body = format!(
            r#"{{"format":1,"algorithm":"blake3","documents":{{"src/a.c":"{h}","src/a.c":"{h}"}}}}"#
        );
        let err = parse_source_manifest(body.as_bytes()).unwrap_err();
        assert!(format!("{err:#}").contains("duplicate"), "got: {err:#}");
    }

    #[test]
    fn rejects_oversized_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("big.json");
        std::fs::write(&p, vec![b' '; MAX_MANIFEST_BYTES as usize + 1]).unwrap();
        let err = load_source_manifest(&p).unwrap_err();
        assert!(format!("{err:#}").contains("limit"), "got: {err:#}");
    }
}
