//! Authoritative per-language capabilities exposed by the API.
//!
//! This list is intentionally explicit: detection is not the same as parsing,
//! parsing is not compiler-grade xref, and SCIP import is an external-origin
//! protocol rather than a bundled per-language producer.

use serde::Serialize;
use xref_core::Language;

#[derive(Debug, Clone, Serialize)]
pub struct LanguageCapability {
    pub id: &'static str,
    pub name: &'static str,
    pub extensions: &'static [&'static str],
    /// Detected by file name/extension and available to L0 text search.
    pub l0_search: bool,
    /// Parsed by the tree-sitter L1 layer.
    pub l1_parse: bool,
    /// Heuristic symbol/reference extraction from the L1 parse.
    pub l1_xref: bool,
    /// How L2 evidence can enter: currently only external SCIP imports.
    pub l2_import: &'static str,
    /// CodeMirror has a dedicated grammar for the viewer.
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
            l0_search: true,
            l1_parse: false,
            l1_xref: false,
            l2_import: "external-scip",
            render_highlight: false,
            notes: "detected for L0 only; no Kotlin grammar is registered",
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
        LanguageCapability {
            id: "typescript",
            name: "typescript",
            extensions: &["ts", "mts", "cts", "tsx"],
            l0_search: true,
            l1_parse: true,
            l1_xref: true,
            l2_import: "external-scip",
            render_highlight: true,
            notes: "tree-sitter TSX grammar; .ts and .tsx share this parser",
        },
        cap(Language::Rust, &["rs"], true, "tree-sitter Rust"),
        text_only(Language::Go, &["go"], true, "detected for L0 only"),
        text_only(
            Language::Shell,
            &["sh", "bash", "zsh", "fish"],
            false,
            "detected for L0 only; no shell grammar",
        ),
        text_only(
            Language::Make,
            &["mk", "Makefile", "Android.mk", "CMakeLists.txt"],
            false,
            "build files are text-only in L1",
        ),
        text_only(
            Language::Blueprint,
            &["bp", "Android.bp", "Blueprints"],
            false,
            "Android.bp is text-only in L1",
        ),
        text_only(
            Language::Markdown,
            &["md", "markdown"],
            false,
            "L0 text only",
        ),
        text_only(Language::Xml, &["xml", "xsd", "xsl"], false, "L0 text only"),
        text_only(Language::Json, &["json", "jsonc"], false, "L0 text only"),
        LanguageCapability {
            id: "other",
            name: "other",
            extensions: &[],
            l0_search: false,
            l1_parse: false,
            l1_xref: false,
            l2_import: "none",
            render_highlight: false,
            notes: "unknown extension; text search still depends on the file being indexed",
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
        l0_search: true,
        l1_parse: lang.is_parsed(),
        l1_xref: lang.is_parsed(),
        l2_import: "external-scip",
        render_highlight: highlight,
        notes,
    }
}

fn text_only(
    lang: Language,
    extensions: &'static [&'static str],
    highlight: bool,
    notes: &'static str,
) -> LanguageCapability {
    LanguageCapability {
        id: lang.name(),
        name: lang.name(),
        extensions,
        l0_search: true,
        l1_parse: false,
        l1_xref: false,
        l2_import: "none",
        render_highlight: highlight,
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
            "rust",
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
