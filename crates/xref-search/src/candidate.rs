//! Conservative trigram candidate planning.
//!
//! The planner turns a regex HIR into a `Constraint` over trigrams. It must
//! never exclude a document that the regex could match: any construct whose
//! necessity cannot be proven yields `All` (the unit of AND, absorbing in OR).
//!
//! Semantics:
//! - `And(parts)`: every part must hold (all trigrams must be present).
//! - `Or(parts)`: at least one branch holds; `All` absorbs.
//! - `Gram(g)`: the document must contain trigram `g`.
//! - `All`: no constraint.
//! - `None`: provably matches nothing.

use regex_syntax::hir::{Hir, HirKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Constraint {
    All,
    None,
    Gram(u32),
    And(Vec<Constraint>),
    Or(Vec<Constraint>),
}

impl Constraint {
    pub fn and(parts: impl IntoIterator<Item = Constraint>) -> Constraint {
        let mut out: Vec<Constraint> = Vec::new();
        for p in parts {
            match p {
                Constraint::All => {}
                Constraint::None => return Constraint::None,
                Constraint::And(inner) => out.extend(inner),
                other => out.push(other),
            }
        }
        match out.len() {
            0 => Constraint::All,
            1 => out.pop().unwrap(),
            _ => Constraint::And(out),
        }
    }

    pub fn or(parts: impl IntoIterator<Item = Constraint>) -> Constraint {
        let mut out: Vec<Constraint> = Vec::new();
        for p in parts {
            match p {
                Constraint::All => return Constraint::All,
                Constraint::None => {}
                Constraint::Or(inner) => out.extend(inner),
                other => out.push(other),
            }
        }
        match out.len() {
            0 => Constraint::None,
            1 => out.pop().unwrap(),
            _ => Constraint::Or(out),
        }
    }

    pub fn is_all(&self) -> bool {
        matches!(self, Constraint::All)
    }
}

/// Constraint for a plain literal (substring or phrase).
///
/// Trigrams are ASCII-lowercased to match the index, which folds ASCII case
/// only. Non-ASCII case-insensitive matching is handled by the caller (it
/// must fall back to `All`).
pub fn literal(bytes: &[u8]) -> Constraint {
    if bytes.len() < 3 {
        return Constraint::All;
    }
    let lowered: Vec<u8> = bytes.iter().map(|b| b.to_ascii_lowercase()).collect();
    let mut grams: Vec<u32> = Vec::new();
    for w in lowered.windows(3) {
        let g = (w[0] as u32) | ((w[1] as u32) << 8) | ((w[2] as u32) << 16);
        if !grams.contains(&g) {
            grams.push(g);
        }
    }
    Constraint::and(grams.into_iter().map(Constraint::Gram))
}

/// Constraint for a regex. Returns an error for regexes that the Rust regex
/// dialect does not support (look-around, backreferences, ...).
pub fn for_regex(pattern: &str) -> Result<Constraint, String> {
    let hir = regex_syntax::parse(pattern).map_err(|e| e.to_string())?;
    Ok(from_hir(&hir))
}

pub fn from_hir(hir: &Hir) -> Constraint {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => Constraint::All,
        HirKind::Literal(lit) => literal(&lit.0),
        HirKind::Class(_) => Constraint::All,
        HirKind::Repetition(rep) => {
            if rep.min == 0 {
                Constraint::All
            } else if hir.properties().minimum_len().unwrap_or(0) == 0 {
                // The repeated sub-expression can match empty: its literals
                // are not guaranteed to occur.
                Constraint::All
            } else {
                from_hir(&rep.sub)
            }
        }
        HirKind::Capture(cap) => from_hir(&cap.sub),
        HirKind::Concat(parts) => Constraint::and(parts.iter().map(from_hir)),
        HirKind::Alternation(parts) => Constraint::or(parts.iter().map(from_hir)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grams(c: &Constraint) -> Vec<u32> {
        match c {
            Constraint::Gram(g) => vec![*g],
            Constraint::And(p) | Constraint::Or(p) => p.iter().flat_map(grams).collect(),
            _ => vec![],
        }
    }

    fn gram(s: &str) -> u32 {
        let b = s.as_bytes();
        (b[0] as u32) | ((b[1] as u32) << 8) | ((b[2] as u32) << 16)
    }

    #[test]
    fn short_literal_is_all() {
        assert_eq!(literal(b"ab"), Constraint::All);
    }

    #[test]
    fn plain_literal_becomes_and_of_grams() {
        let c = literal(b"abcd");
        assert!(matches!(c, Constraint::And(_)));
        assert_eq!(
            grams(&c),
            vec![
                (b'a' as u32) | ((b'b' as u32) << 8) | ((b'c' as u32) << 16),
                (b'b' as u32) | ((b'c' as u32) << 8) | ((b'd' as u32) << 16),
            ]
        );
    }

    #[test]
    fn alternation_with_unconstrained_branch_is_all() {
        // "abcdef|xy" -> Or(And(grams), All) -> All
        assert_eq!(for_regex("abcdef|xy").unwrap(), Constraint::All);
    }

    #[test]
    fn alternation_of_long_literals_is_or() {
        let c = for_regex("abcdef|ghijkl").unwrap();
        assert!(matches!(c, Constraint::Or(_)));
    }

    #[test]
    fn concat_requires_all_parts() {
        // "foo.*bar" -> And(foo grams, All, bar grams)
        let c = for_regex("foo.*bar").unwrap();
        assert!(matches!(c, Constraint::And(_)));
        let g = grams(&c);
        assert!(g.len() >= 2);
    }

    #[test]
    fn quantifier_with_min_zero_or_emptiable_sub_is_all() {
        // "abcd?": matching "abc" or "abcd" always contains "abc".
        let c = for_regex("abcd?").unwrap();
        assert_eq!(grams(&c), vec![gram("abc")]);
        assert_eq!(for_regex("(ab)*cd").unwrap(), Constraint::All);
        // min>=1 and sub cannot be empty: the literal is still required.
        let c = for_regex("(abcd)+").unwrap();
        assert!(!c.is_all());
    }

    #[test]
    fn class_has_no_literal() {
        assert_eq!(for_regex("[a-z]").unwrap(), Constraint::All);
        assert_eq!(for_regex("a.c").unwrap(), Constraint::All);
    }

    #[test]
    fn unsupported_regex_is_rejected() {
        assert!(for_regex("(?<=foo)bar").is_err());
        assert!(for_regex(r"(a)\1").is_err());
    }

    #[test]
    fn case_flag_folds_into_class_conservatively() {
        // (?i)abc: regex-syntax lowers this into classes, planner says All.
        assert_eq!(for_regex("(?i)abc").unwrap(), Constraint::All);
    }
}
