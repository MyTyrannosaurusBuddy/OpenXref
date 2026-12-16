//! Authoritative per-language capabilities exposed by the API.
//!
//! This list is intentionally explicit: detection is not the same as parsing,
//! parsing is not compiler-grade xref, and SCIP import is a generic
//! external-origin importer rather than a verified bundled producer.

use serde::Serialize;
use xref_core::Language;

#[derive(Debug, Clone, Serialize)]
pub struct LanguageCapability {
    pub id: &'static str,
    pub name: &'static str,
    /// Lower-case extensions, without the dot.
    pub extensions: &'static [&'static str],
    /// Exact file names that override the extension (Make/Blueprint).
    pub filenames: &'static [&'static str],
    /// Detected and eligible for L0 text indexing/search.
    pub l0_search: bool,
    /// Parsed by the tree-sitter L1 layer.
    pub l1_parse: bool,
    /// Heuristic symbol/reference extraction from the L1 parse.
    pub l1_xref: bool,
    /// Generic external SCIP import is accepted for this detected file.
    pub l2_import: &'static str,
    /// A real per-language SCIP producer has passed validation. False today
    /// for every language; scip-clang/scip-java remain #39 work.
    pub l2_verified_producer: bool,
    /// CodeMirror has a grammar for the viewer.
    pub render_highlight: bool,
    pub notes: &'static str,
}

pub fn language_capabilities() -> Vec<LanguageCapability> {
    vec![
        cap(
            Language::C,
            &["c", "h"],
            true,
            "tree-sitter C; headers may be promoted to C++ by content sniff",
        ),
        cap(
            Language::Cpp,
            &[
                "cc", "cpp", "cxx", "c++", "hh", "hpp", "hxx", "h++", "inl", "inc",
            ],
            true,
            "tree-sitter C++; class/tag scopes are heuristic",
        ),
        cap(
            Language::Java,
            &["java"],
            true,
            "tree-sitter Java; dotted imports are package-path aware",
        ),
        LanguageCapability {
            id: "kotlin",
            name: "kotlin",
            extensions: &["kt", "kts"],
            filenames: &[],
            l0_search: true,
            l1_parse: false,
            l1_xref: false,
            l2_import: "external-scip",
            l2_verified_producer: false,
            render_highlight: true,
            notes: "detected for L0 only; no Kotlin grammar; viewer uses Java grammar fallback",
        },
        cap(
            Language::Python,
            &["py", "pyi", "pyw"],
            true,
            "tree-sitter Python",
        ),
        cap(
            Language::JavaScript,
            &["js", "mjs", "cjs", "jsx"],
            true,
            "tree-sitter JavaScript; JSX is accepted by the grammar",
        ),
        cap(
            Language::TypeScript,
            &["ts", "mts", "cts"],
            true,
            "tree-sitter TypeScript grammar; angle-bracket type assertions are valid; `lang:typescript` is a family filter including TSX; `lang:plain-ts` selects only .ts",
        ),
        cap(
            Language::Tsx,
            &["tsx"],
            true,
            "tree-sitter TSX grammar; JSX is valid, angle-bracket type assertions are not; `lang:tsx` is exact",
        ),
        cap(Language::Rust, &["rs"], true, "tree-sitter Rust"),
        cap(
            Language::Mig,
            &["defs"],
            false,
            "MIG interface definitions; routine/simpleroutine entry points are indexed",
        ),
        text_only(Language::Go, &["go"], "detected for L0 only; no Go grammar"),
        text_only(
            Language::Shell,
            &["sh", "bash", "zsh", "fish"],
            "detected for L0 only; no shell grammar",
        ),
        LanguageCapability {
            id: "make",
            name: "make",
            extensions: &["mk"],
            filenames: &[
                "Makefile",
                "makefile",
                "GNUmakefile",
                "Android.mk",
                "CMakeLists.txt",
            ],
            l0_search: true,
            l1_parse: false,
            l1_xref: false,
            l2_import: "external-scip",
            l2_verified_producer: false,
            render_highlight: false,
            notes: "build files are text-only in L1",
        },
        LanguageCapability {
            id: "blueprint",
            name: "blueprint",
            extensions: &["bp"],
            filenames: &["Android.bp", "Blueprints"],
            l0_search: true,
            l1_parse: false,
            l1_xref: false,
            l2_import: "external-scip",
            l2_verified_producer: false,
            render_highlight: false,
            notes: "Android.bp is text-only in L1",
        },
        text_only(Language::Markdown, &["md", "markdown"], "L0 text only"),
        text_only(Language::Xml, &["xml", "xsd", "xsl"], "L0 text only"),
        text_only(Language::Json, &["json", "jsonc"], "L0 text only"),
        LanguageCapability {
            id: "other",
            name: "other",
            extensions: &[],
            filenames: &[],
            l0_search: true,
            l1_parse: false,
            l1_xref: false,
            l2_import: "external-scip",
            l2_verified_producer: false,
            render_highlight: false,
            notes: "unknown extension; indexing still depends on size/encoding/exclude policy",
        },
    ]
}

fn cap(
    lang: Language,
    extensions: &'static [&'static str],
    highlight: bool,
    notes: &'static str,
) -> LanguageCapability {
    LanguageCapability {
        id: lang.name(),
        name: lang.name(),
        extensions,
        filenames: &[],
        l0_search: true,
        l1_parse: lang.is_parsed(),
        l1_xref: lang.is_parsed(),
        l2_import: "external-scip",
        l2_verified_producer: false,
        render_highlight: highlight,
        notes,
    }
}

fn text_only(
    lang: Language,
    extensions: &'static [&'static str],
    notes: &'static str,
) -> LanguageCapability {
    LanguageCapability {
        id: lang.name(),
        name: lang.name(),
        extensions,
        filenames: &[],
        l0_search: true,
        l1_parse: false,
        l1_xref: false,
        l2_import: "external-scip",
        l2_verified_producer: false,
        render_highlight: false,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kotlin_is_text_only_and_c_is_parsed() {
        let caps = language_capabilities();
        let kotlin = caps.iter().find(|c| c.id == "kotlin").unwrap();
        assert!(kotlin.l0_search);
        assert!(!kotlin.l1_parse);
        assert!(!kotlin.l1_xref);
        let c = caps.iter().find(|c| c.id == "c").unwrap();
        assert!(c.l1_parse);
        assert!(c.l1_xref);
    }

    #[test]
    fn capabilities_match_the_actual_registry() {
        let caps = language_capabilities();
        for cap in &caps {
            if cap.id == "other" || cap.id == "tsx" {
                continue;
            }
            let lang = Language::from_name(cap.id).unwrap();
            assert_eq!(cap.l1_parse, lang.is_parsed(), "{}", cap.id);
        }
        let ts = caps.iter().find(|c| c.id == "typescript").unwrap();
        let tsx = caps.iter().find(|c| c.id == "tsx").unwrap();
        assert!(ts.l1_parse && tsx.l1_parse);
        assert!(ts.extensions.contains(&"ts") && !ts.extensions.contains(&"tsx"));
        assert_eq!(tsx.extensions, &["tsx"]);
        assert!(!caps.iter().any(|c| c.l2_verified_producer));
        let other = caps.iter().find(|c| c.id == "other").unwrap();
        assert!(other.l0_search);
        let go = caps.iter().find(|c| c.id == "go").unwrap();
        assert!(!go.render_highlight);
        let make = caps.iter().find(|c| c.id == "make").unwrap();
        assert!(make.filenames.contains(&"Android.mk"));
    }

    #[test]
    fn every_language_has_one_capability_row() {
        let caps = language_capabilities();
        for id in [
            "c",
            "c++",
            "java",
            "kotlin",
            "python",
            "javascript",
            "typescript",
            "tsx",
            "rust",
            "mig",
            "go",
            "shell",
            "make",
            "blueprint",
            "markdown",
            "xml",
            "json",
            "other",
        ] {
            assert_eq!(
                caps.iter().filter(|c| c.id == id).count(),
                1,
                "missing or duplicate capability for {id}"
            );
        }
    }
}
