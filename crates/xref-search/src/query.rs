//! Query language: `foo bar`, `"exact phrase"`, `/regex/`, `file:`, `lang:`,
//! `sym:`, `-path:`, `case:yes`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pattern {
    Substring(String),
    Phrase(String),
    Regex(String),
}

impl Pattern {
    pub fn text(&self) -> &str {
        match self {
            Pattern::Substring(s) | Pattern::Phrase(s) | Pattern::Regex(s) => s,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryTerm {
    Pattern(Pattern),
    /// Path filter (substring or regex, applied to the file path).
    File(String),
    Lang(String),
    Symbol(String),
    /// Excluded path filter.
    NegPath(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub terms: Vec<QueryTerm>,
    pub case_sensitive: bool,
}

impl Query {
    pub fn patterns(&self) -> impl Iterator<Item = &Pattern> {
        self.terms.iter().filter_map(|t| match t {
            QueryTerm::Pattern(p) => Some(p),
            _ => None,
        })
    }

    pub fn langs(&self) -> impl Iterator<Item = &str> {
        self.terms.iter().filter_map(|t| match t {
            QueryTerm::Lang(l) => Some(l.as_str()),
            _ => None,
        })
    }

    pub fn file_filters(&self) -> impl Iterator<Item = &str> {
        self.terms.iter().filter_map(|t| match t {
            QueryTerm::File(f) => Some(f.as_str()),
            _ => None,
        })
    }

    pub fn neg_paths(&self) -> impl Iterator<Item = &str> {
        self.terms.iter().filter_map(|t| match t {
            QueryTerm::NegPath(f) => Some(f.as_str()),
            _ => None,
        })
    }

    pub fn symbols(&self) -> impl Iterator<Item = &str> {
        self.terms.iter().filter_map(|t| match t {
            QueryTerm::Symbol(s) => Some(s.as_str()),
            _ => None,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

/// Parse a query string. Never fails: unrecognized syntax degrades to a
/// substring pattern.
pub fn parse_query(input: &str) -> Query {
    let mut q = Query {
        terms: Vec::new(),
        case_sensitive: false,
    };
    for tok in tokenize(input) {
        parse_token(&tok, &mut q);
    }
    q
}

/// Split on whitespace, keeping quoted and slash-delimited segments intact.
fn tokenize(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut in_regex = false;
    let mut escaped = false;
    for c in input.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' => {
                cur.push(c);
                escaped = true;
            }
            '"' if !in_regex => {
                in_quote = !in_quote;
                cur.push(c);
            }
            '/' if !in_quote && !in_regex && cur.is_empty() => {
                in_regex = true;
                cur.push(c);
            }
            '/' if !in_quote && in_regex => {
                in_regex = false;
                cur.push(c);
            }
            c if c.is_whitespace() && !in_quote && !in_regex => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn unquote(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn parse_token(tok: &str, q: &mut Query) {
    if tok.is_empty() {
        return;
    }
    // Negated path filter.
    if let Some(rest) = tok.strip_prefix('-') {
        if let Some((key, value)) = split_field(rest) {
            if matches!(key, "path" | "file") {
                let v = unquote(value);
                if !v.is_empty() {
                    q.terms.push(QueryTerm::NegPath(v.to_string()));
                }
                return;
            }
        }
        // Fall through: a leading '-' on a plain pattern is just a character.
    }

    if let Some((key, value)) = split_field(tok) {
        let v = unquote(value);
        match key {
            "file" | "path" if !v.is_empty() => {
                q.terms.push(QueryTerm::File(v.to_string()));
                return;
            }
            "lang" | "language" if !v.is_empty() => {
                q.terms.push(QueryTerm::Lang(v.to_string()));
                return;
            }
            "sym" | "symbol" if !v.is_empty() => {
                q.terms.push(QueryTerm::Symbol(v.to_string()));
                return;
            }
            "case" => {
                q.case_sensitive = matches!(v, "yes" | "true" | "sensitive" | "on");
                return;
            }
            _ => {}
        }
    }

    // /regex/
    if tok.len() >= 3 && tok.starts_with('/') && tok.ends_with('/') {
        q.terms.push(QueryTerm::Pattern(Pattern::Regex(
            tok[1..tok.len() - 1].to_string(),
        )));
        return;
    }

    // "phrase"
    if tok.len() >= 2 && tok.starts_with('"') && tok.ends_with('"') {
        q.terms.push(QueryTerm::Pattern(Pattern::Phrase(
            tok[1..tok.len() - 1].to_string(),
        )));
        return;
    }

    q.terms
        .push(QueryTerm::Pattern(Pattern::Substring(tok.to_string())));
}

/// Split `key:value` at the first ':' that is not inside quotes.
fn split_field(tok: &str) -> Option<(&str, &str)> {
    let mut in_quote = false;
    for (i, c) in tok.char_indices() {
        match c {
            '"' => in_quote = !in_quote,
            ':' if !in_quote => {
                if i == 0 {
                    return None;
                }
                return Some((&tok[..i], &tok[i + 1..]));
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(q: &str) -> Vec<Pattern> {
        parse_query(q).patterns().cloned().collect()
    }

    #[test]
    fn plain_terms_are_and_substrings() {
        assert_eq!(
            patterns("foo bar"),
            vec![
                Pattern::Substring("foo".into()),
                Pattern::Substring("bar".into())
            ]
        );
    }

    #[test]
    fn phrase_and_regex() {
        assert_eq!(
            patterns("\"foo bar\" /ba[rz]+/"),
            vec![
                Pattern::Phrase("foo bar".into()),
                Pattern::Regex("ba[rz]+".into())
            ]
        );
    }

    #[test]
    fn field_filters() {
        let q = parse_query("file:\\.h$ lang:c++ sym:main -path:test/ hello");
        assert_eq!(q.file_filters().collect::<Vec<_>>(), vec![r"\.h$"]);
        assert_eq!(q.langs().collect::<Vec<_>>(), vec!["c++"]);
        assert_eq!(q.symbols().collect::<Vec<_>>(), vec!["main"]);
        assert_eq!(q.neg_paths().collect::<Vec<_>>(), vec!["test/"]);
        assert_eq!(
            q.patterns().cloned().collect::<Vec<_>>(),
            vec![Pattern::Substring("hello".into())]
        );
    }

    #[test]
    fn case_flag() {
        assert!(!parse_query("Foo").case_sensitive);
        assert!(parse_query("case:yes Foo").case_sensitive);
        assert!(!parse_query("case:no Foo").case_sensitive);
    }

    #[test]
    fn quoted_field_value() {
        let q = parse_query("file:\"a b/c.cpp\"");
        assert_eq!(q.file_filters().collect::<Vec<_>>(), vec!["a b/c.cpp"]);
    }

    #[test]
    fn unmatched_quote_degrades_gracefully() {
        let q = parse_query("\"unterminated");
        assert_eq!(q.terms.len(), 1);
    }

    #[test]
    fn regex_is_terminated_before_filters() {
        let toks = tokenize("/foo.*/ lang:c");
        assert_eq!(toks, vec!["/foo.*/", "lang:c"]);
        let q = parse_query("/foo.*/ lang:c");
        assert_eq!(q.langs().collect::<Vec<_>>(), vec!["c"]);
    }

    #[test]
    fn escaped_slash_stays_in_regex() {
        let toks = tokenize(r"/a\/b/ file:x");
        assert_eq!(toks, vec![r"/a\/b/", "file:x"]);
    }

    #[test]
    fn slash_inside_plain_token_is_not_a_regex_delimiter() {
        let toks = tokenize("file:foo/bar baz");
        assert_eq!(toks, vec!["file:foo/bar", "baz"]);
    }
}
