//! Language detection from file names and extensions.

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    C,
    Cpp,
    Java,
    Kotlin,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Rust,
    Go,
    Mig,
    Shell,
    Make,
    Blueprint,
    Markdown,
    Xml,
    Json,
    Other,
}

impl Language {
    /// Stable short name used in indexes and query filters.
    pub fn name(self) -> &'static str {
        match self {
            Language::C => "c",
            Language::Cpp => "c++",
            Language::Java => "java",
            Language::Kotlin => "kotlin",
            Language::Python => "python",
            Language::JavaScript => "javascript",
            Language::TypeScript => "typescript",
            Language::Tsx => "tsx",
            Language::Rust => "rust",
            Language::Go => "go",
            Language::Mig => "mig",
            Language::Shell => "shell",
            Language::Make => "make",
            Language::Blueprint => "blueprint",
            Language::Markdown => "markdown",
            Language::Xml => "xml",
            Language::Json => "json",
            Language::Other => "other",
        }
    }

    pub fn from_name(name: &str) -> Option<Language> {
        Some(match name.to_ascii_lowercase().as_str() {
            "c" => Language::C,
            "c++" | "cpp" | "cxx" | "cc" => Language::Cpp,
            "java" => Language::Java,
            "kotlin" | "kt" => Language::Kotlin,
            "python" | "py" => Language::Python,
            "javascript" | "js" => Language::JavaScript,
            "typescript" | "ts" => Language::TypeScript,
            "tsx" => Language::Tsx,
            "rust" | "rs" => Language::Rust,
            "go" => Language::Go,
            "mig" | "defs" => Language::Mig,
            "shell" | "sh" | "bash" => Language::Shell,
            "make" => Language::Make,
            "blueprint" | "bp" => Language::Blueprint,
            "markdown" | "md" => Language::Markdown,
            "xml" => Language::Xml,
            "json" => Language::Json,
            "other" => Language::Other,
            _ => return None,
        })
    }

    /// Whether a tree-sitter grammar is wired up for this language in xref-parse.
    /// Keep this in sync with `xref_parse::langs::config_for`; Kotlin is
    /// detected for L0 search but has no grammar yet.
    pub fn is_parsed(self) -> bool {
        matches!(
            self,
            Language::C
                | Language::Cpp
                | Language::Java
                | Language::Python
                | Language::JavaScript
                | Language::TypeScript
                | Language::Tsx
                | Language::Rust
                | Language::Mig
        )
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Detect a language from a path (file name takes precedence over extension).
pub fn detect(path: &Path) -> Language {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();

    // Exact file names first.
    match file_name {
        "Android.bp" | "Blueprints" => return Language::Blueprint,
        "Android.mk" | "Makefile" | "makefile" | "GNUmakefile" => return Language::Make,
        "CMakeLists.txt" => return Language::Make,
        _ => {}
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match ext.as_str() {
        "c" => Language::C,
        "h" => {
            // Headers: default to C; callers may refine using the repo mix.
            Language::C
        }
        "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "h++" | "inl" | "inc" => {
            Language::Cpp
        }
        "java" => Language::Java,
        "kt" | "kts" => Language::Kotlin,
        "py" | "pyi" | "pyw" => Language::Python,
        "js" | "mjs" | "cjs" | "jsx" => Language::JavaScript,
        "ts" | "mts" | "cts" => Language::TypeScript,
        "tsx" => Language::Tsx,
        "rs" => Language::Rust,
        "go" => Language::Go,
        "defs" => Language::Mig,
        "sh" | "bash" | "zsh" | "fish" => Language::Shell,
        "mk" => Language::Make,
        "bp" => Language::Blueprint,
        "md" | "markdown" => Language::Markdown,
        "xml" | "xsd" | "xsl" => Language::Xml,
        "json" | "jsonc" => Language::Json,
        _ => Language::Other,
    }
}

/// Detect a language, using file content for ambiguous header extensions.
///
/// `.h` defaults to C, but C++ headers use the same extension; a header with
/// C++ constructs must be parsed as C++ or its classes/namespaces vanish.
pub fn detect_with_content(path: &Path, bytes: &[u8]) -> Language {
    let lang = detect(path);
    let is_dot_h = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("h"))
        .unwrap_or(false);
    if lang == Language::C && is_dot_h {
        // Truncate raw bytes first: slicing a str at an offset inside a
        // multi-byte character would panic. Comments and string literals are
        // blanked before sniffing: XNU C headers often mention "class " in a
        // comment, which used to misclassify the whole file as C++.
        let raw = &bytes[..bytes.len().min(64 * 1024)];
        let sample = strip_cpp_noise(raw);
        const CPP_MARKERS: &[&[u8]] = &[
            b"class ",
            b"namespace ",
            b"template<",
            b"template <",
            b"public:",
            b"private:",
            b"protected:",
            b"::",
        ];
        if CPP_MARKERS
            .iter()
            .any(|marker| sample.windows(marker.len()).any(|window| window == *marker))
        {
            return Language::Cpp;
        }
    }
    lang
}

fn digit_allowed(radix: u8, byte: u8) -> bool {
    match radix {
        16 => byte.is_ascii_hexdigit(),
        2 => byte == b'0' || byte == b'1',
        _ => byte.is_ascii_digit(),
    }
}

/// Blank `//`, `/* ... */`, string and character literals while preserving
/// byte length and newlines, for C/C++ header sniffing only.
///
/// C++14 numeric digit separators (`1'000`, `0xAB'CD'EF`) are not character
/// literals. The scanner tracks the current numeric token and its radix in a
/// single forward pass so every separator in one token uses the original radix
/// without rescanning the token.
fn strip_cpp_noise(bytes: &[u8]) -> Vec<u8> {
    #[derive(Clone, Copy)]
    enum State {
        Code,
        LineComment,
        BlockComment,
        String { quote: u8 },
    }
    let mut out = bytes.to_vec();
    let mut state = State::Code;
    let mut escaped = false;
    let mut numeric_radix: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        let next = bytes.get(i + 1).copied();
        match state {
            State::Code => {
                if byte == b'/' && next == Some(b'/') {
                    state = State::LineComment;
                    numeric_radix = None;
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    continue;
                }
                if byte == b'/' && next == Some(b'*') {
                    state = State::BlockComment;
                    numeric_radix = None;
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    continue;
                }
                if byte == b'"' {
                    state = State::String { quote: byte };
                    numeric_radix = None;
                    out[i] = b' ';
                } else if byte == b'\'' {
                    let separator = numeric_radix.is_some_and(|radix| {
                        i > 0
                            && i + 1 < bytes.len()
                            && digit_allowed(radix, bytes[i - 1])
                            && digit_allowed(radix, bytes[i + 1])
                    });
                    if !separator {
                        state = State::String { quote: byte };
                        numeric_radix = None;
                        out[i] = b' ';
                    }
                } else if numeric_radix.is_some() {
                    let continues = byte.is_ascii_alphanumeric()
                        || byte == b'_'
                        || byte == b'.'
                        || ((byte == b'+' || byte == b'-')
                            && i > 0
                            && matches!(bytes[i - 1], b'e' | b'E' | b'p' | b'P'));
                    if !continues {
                        numeric_radix = None;
                    }
                } else if byte.is_ascii_digit()
                    && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
                {
                    numeric_radix = Some(if byte == b'0' && matches!(next, Some(b'x' | b'X')) {
                        16
                    } else if byte == b'0' && matches!(next, Some(b'b' | b'B')) {
                        2
                    } else {
                        10
                    });
                } else if byte == b'.'
                    && next.is_some_and(|byte| byte.is_ascii_digit())
                    && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
                {
                    numeric_radix = Some(10);
                }
            }
            State::LineComment => {
                if byte == b'\n' {
                    state = State::Code;
                } else {
                    out[i] = b' ';
                }
            }
            State::BlockComment => {
                if byte == b'*' && next == Some(b'/') {
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    state = State::Code;
                    continue;
                }
                if byte != b'\n' {
                    out[i] = b' ';
                }
            }
            State::String { quote } => {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == quote {
                    state = State::Code;
                }
                if byte != b'\n' {
                    out[i] = b' ';
                }
            }
        }
        i += 1;
    }
    out
}

/// Languages whose source text is always UTF-8-ish and worth parsing.
pub fn is_source(lang: Language) -> bool {
    !matches!(lang, Language::Other | Language::Markdown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn detects_common_languages() {
        let cases = [
            ("src/main.c", Language::C),
            ("src/foo.cc", Language::Cpp),
            ("src/Foo.java", Language::Java),
            ("src/Foo.kt", Language::Kotlin),
            ("tools/x.py", Language::Python),
            ("web/app.ts", Language::TypeScript),
            ("web/app.tsx", Language::Tsx),
            ("web/app.js", Language::JavaScript),
            ("kernel/lib.rs", Language::Rust),
            ("Android.bp", Language::Blueprint),
            ("Android.mk", Language::Make),
            ("README.md", Language::Markdown),
        ];
        for (p, want) in cases {
            assert_eq!(detect(&PathBuf::from(p)), want, "path {p}");
        }
    }

    #[test]
    fn header_content_disambiguates_cpp() {
        use std::path::PathBuf;
        let h = PathBuf::from("inc/status.h");
        assert_eq!(detect_with_content(&h, b"int f(void);\n"), Language::C);
        assert_eq!(
            detect_with_content(&h, b"class Status { public: Status(); };\n"),
            Language::Cpp
        );
        assert_eq!(
            detect_with_content(&h, b"namespace n { int x; }\n"),
            Language::Cpp
        );
        assert_eq!(
            detect_with_content(
                &h,
                b"/* sfi_class (XXX) and class words in comments */\nint f(void);\n",
            ),
            Language::C
        );
        assert_eq!(
            detect_with_content(&h, b"const char *s = \"class X::y\";\n"),
            Language::C
        );
        assert_eq!(
            detect_with_content(&h, b"// namespace n\nint f(void);\n"),
            Language::C
        );
        // Non-header paths are unaffected.
        assert_eq!(
            detect_with_content(&PathBuf::from("a.c"), b"class X {};\n"),
            Language::C
        );
    }

    #[test]
    fn numeric_digit_separators_do_not_hide_cpp_markers() {
        use std::path::PathBuf;
        let h = PathBuf::from("digit.h");
        for src in [
            &b"constexpr auto count = 1'000;\nnamespace demo { int f(); }\n"[..],
            &b"constexpr auto hex = 0xFF'FF;\nclass Demo {};\n"[..],
            &b"constexpr auto bin = 0b1010'0101;\nnamespace n { int g(); }\n"[..],
            &b"constexpr auto many = 1'000'000;\ntemplate<int N> struct X {};\n"[..],
            &b"constexpr auto real = 1.5'0;\nnamespace demo {}\n"[..],
            &b"constexpr auto count = 0xAB'CD'EF;\nnamespace demo { int f(); }\n"[..],
            &b"constexpr auto count = 0x12'34'AF;\nnamespace demo { int f(); }\n"[..],
            &b"const char c = u8'a';\nnamespace demo { int f(); }\n"[..],
            &b"const wchar_t c = L'a';\nclass Demo {};\n"[..],
        ] {
            assert_eq!(
                detect_with_content(&h, src),
                Language::Cpp,
                "expected C++ for {}",
                String::from_utf8_lossy(src)
            );
        }
        // Real character literals still mask their contents; C headers stay C.
        assert_eq!(
            detect_with_content(
                &h,
                b"char quote = '\'';\nconst char *s = \"class Fake {}\";\nint f(void);\n"
            ),
            Language::C
        );
    }

    #[test]
    fn header_sniff_does_not_panic_mid_character() {
        // A multi-byte character straddles the 64 KiB sniff window.
        let mut bytes = vec![b'a'; 64 * 1024 - 1];
        bytes.extend_from_slice("中".as_bytes());
        bytes.extend_from_slice(b"\nclass X {};\n");
        let h = PathBuf::from("x.h");
        let got = detect_with_content(&h, &bytes);
        assert_eq!(got, detect_with_content(&h, &bytes), "deterministic");
        // The C++ marker is past the window, so it stays C.
        assert_eq!(got, Language::C);
    }

    #[test]
    fn kotlin_is_detected_but_not_claimed_as_parsed() {
        assert_eq!(detect(Path::new("src/Foo.kt")), Language::Kotlin);
        assert!(!Language::Kotlin.is_parsed());
        assert!(Language::C.is_parsed());
    }

    #[test]
    fn mig_defs_is_detected_and_parsed() {
        assert_eq!(
            detect(Path::new("osfmk/UserNotification/UNDReply.defs")),
            Language::Mig
        );
        assert!(Language::Mig.is_parsed());
        assert_eq!(Language::from_name("mig"), Some(Language::Mig));
    }

    #[test]
    fn roundtrips_names() {
        for lang in [
            Language::C,
            Language::Cpp,
            Language::Java,
            Language::Kotlin,
            Language::Python,
            Language::Mig,
        ] {
            assert_eq!(Language::from_name(lang.name()), Some(lang));
        }
    }
}
