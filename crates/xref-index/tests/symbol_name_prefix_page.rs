//! Library-only fixed-snapshot resumable symbol-name prefix page tests (#318).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use protobuf::Message;
use rusqlite::params;
use scip::types::Index;
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::{
    Searcher, SymbolPrefixEntry, SymbolPrefixPageError, SymbolPrefixPageOutcome,
    SymbolPrefixPageRequest, DEFAULT_SYMBOL_PREFIX_LIMIT, MAX_SYMBOL_PREFIX_BYTES,
    MAX_SYMBOL_PREFIX_LIMIT, MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES, SYMBOL_PREFIX_PAGE_ALGORITHM,
    SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
};
use xref_index::store::Store;

fn build_minimal_index(root: &Path, idx: &Path) -> String {
    build_index(&IndexOptions::new(root, idx)).unwrap();
    fs::read_to_string(idx.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn all_symbol_entries(store: &Store) -> Vec<SymbolPrefixEntry> {
    let mut stmt = store
        .conn()
        .prepare("SELECT id, name, scheme, kind, lang, container FROM symbols")
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok(SymbolPrefixEntry {
                symbol_id: row.get(0)?,
                name: row.get(1)?,
                scheme: row.get(2)?,
                kind: row.get(3)?,
                lang: row.get(4)?,
                container: row.get(5)?,
            })
        })
        .unwrap();
    rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

/// Independent unpaged oracle: load every stored identity, filter by literal
/// UTF-8 bytes `starts_with`, and sort in Rust by `(name bytes, symbol_id)`.
fn oracle_matching(all: &[SymbolPrefixEntry], prefix: &str) -> Vec<SymbolPrefixEntry> {
    let mut matches: Vec<SymbolPrefixEntry> = all
        .iter()
        .filter(|entry| entry.name.as_bytes().starts_with(prefix.as_bytes()))
        .cloned()
        .collect();
    matches.sort_by(|a, b| {
        a.name
            .as_bytes()
            .cmp(b.name.as_bytes())
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    matches
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn forge_cursor_raw_parts(
    pin_hex: &str,
    prefix_hash_hex: &str,
    sort_code: &str,
    id_field: &str,
    name_hash_hex: &str,
) -> String {
    let payload =
        format!("spp1.{pin_hex}.{prefix_hash_hex}.{sort_code}.{id_field}.{name_hash_hex}");
    let checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
    format!("{payload}.{checksum}")
}

/// Test-local writer for valid-checksum cursors, including deliberately
/// semantically invalid keys/pins/prefixes that the API must type-reject.
fn forge_cursor_raw(
    snapshot_id: &str,
    prefix: &str,
    sort_code: &str,
    id_field: &str,
    name_hash_hex: &str,
) -> String {
    forge_cursor_raw_parts(
        &encode_hex(snapshot_id.as_bytes()),
        blake3::hash(prefix.as_bytes()).to_hex().as_ref(),
        sort_code,
        id_field,
        name_hash_hex,
    )
}

fn forge_cursor(snapshot_id: &str, prefix: &str, last_id: i64, last_name: &str) -> String {
    forge_cursor_raw(
        snapshot_id,
        prefix,
        "nid1",
        &last_id.to_string(),
        blake3::hash(last_name.as_bytes()).to_hex().as_ref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn add_symbol(
    store: &mut Store,
    scheme: &str,
    key: &str,
    lang: &str,
    name: &str,
    kind: &str,
    container: Option<&str>,
) -> i64 {
    store
        .upsert_symbol(
            scheme, key, None, lang, name, kind, container, None, None, None, false, "l1",
        )
        .unwrap()
}

fn setup_rich_fixture(root: &Path, idx: &Path) -> (String, Searcher, Vec<SymbolPrefixEntry>) {
    fs::write(root.join("seed.c"), "int seed(void) { return 0; }\n").unwrap();
    let gen = build_minimal_index(root, idx);
    let db = idx.join("generations").join(&gen).join("index.sqlite");
    let orphan_id;
    {
        let mut store = Store::open_rw(&db).unwrap();
        for index in 0..25 {
            let (scheme, lang, kind, container) = match index {
                0 => ("scip", "c", "external", Some("ns")),
                1 => ("l1", "cpp", "method", Some("ClassDup")),
                _ => ("l1", "c", "function", None),
            };
            add_symbol(
                &mut store,
                scheme,
                &format!("dup_key_{index:02}"),
                lang,
                "dup",
                kind,
                container,
            );
        }
        for (key, lang, name, kind, container) in [
            ("k_alpha", "c", "alpha", "function", None),
            ("k_alpha_beta", "c", "alpha_beta", "function", None),
            ("k_alpha_upper", "c", "Alpha", "function", None),
            ("k_alpha_caps", "c", "ALPHA", "function", None),
            ("k_alph", "c", "alph", "function", None),
            ("k_alphb", "c", "alphb", "function", None),
            ("k_alpha_pct", "c", "alpha%_lit", "function", None),
            ("k_alpha_x", "c", "alphaX", "function", None),
            ("k_pct_literal", "c", "%_literal", "function", None),
            ("k_pct_next", "c", "%_next", "function", None),
            ("k_a_pct_b", "c", "a%b", "function", None),
            ("k_a_under_b", "c", "a_b", "function", None),
            ("k_a_x_b", "c", "axb", "function", None),
            ("k_star", "c", "star*name", "function", None),
            ("k_star_x", "c", "starXname", "function", None),
            ("k_plus", "cpp", "foo+bar", "function", Some("space")),
            ("k_plus2", "cpp", "foo+bar2", "function", Some("space")),
            ("k_op", "cpp", "operator++", "function", Some("ns")),
            ("k_nfc", "c", "caf\u{e9}", "function", None),
            ("k_nfd", "c", "cafe\u{0301}", "function", None),
            ("k_cafeteria", "c", "cafeteria", "function", None),
            ("k_zh", "c", "中文名字", "function", Some("模块")),
            ("k_zh2", "c", "中文名", "function", None),
            ("k_zh_space", "c", "中文 空格", "function", None),
            ("k_zh_punct", "c", "中文%_字面", "function", None),
            ("k_spaces", "c", "  spaces  ", "variable", None),
            ("k_dup_short", "c", "du", "function", None),
            ("k_dup_lower_neighbor", "c", "duo", "function", None),
            ("k_dup_upper_neighbor", "c", "duq", "function", None),
            ("k_dup_z", "c", "dupz", "function", None),
            ("k_emoji_1", "c", "emoji\u{1f600}", "function", None),
            ("k_emoji_2", "c", "emoji\u{1f600}2", "function", None),
            ("k_emoji_3", "c", "emoji\u{1f601}", "function", None),
            ("k_max_adj", "c", "max\u{10fffe}", "function", None),
            ("k_max_1", "c", "max\u{10ffff}", "function", None),
            ("k_max_2", "c", "max\u{10ffff}x", "function", None),
            ("k_max_3", "c", "max\u{10ffff}\u{10ffff}", "function", None),
            ("k_max_only_adj", "c", "\u{10fffe}", "function", None),
            ("k_max_only_1", "c", "\u{10ffff}", "function", None),
            ("k_max_only_2", "c", "\u{10ffff}x", "function", None),
            (
                "k_max_only_3",
                "c",
                "\u{10ffff}\u{10ffff}",
                "function",
                None,
            ),
        ] {
            add_symbol(&mut store, "l1", key, lang, name, kind, container);
        }

        // Exact 4096-byte ASCII and multi-byte prefix boundaries plus a
        // >5000-byte symbol name whose continuation cursor must stay bounded.
        let ascii_prefix = "x".repeat(MAX_SYMBOL_PREFIX_BYTES);
        let huge_tail = "y".repeat(5000);
        for (key, name) in [
            ("k_long_exact", ascii_prefix.clone()),
            ("k_long_under", format!("{ascii_prefix}_a")),
            ("k_long_huge", format!("{ascii_prefix}{huge_tail}")),
            ("k_long_z", format!("{ascii_prefix}z")),
        ] {
            add_symbol(&mut store, "l1", key, "c", &name, "function", None);
        }
        let multibyte_prefix = format!("{}a", "中".repeat(1365));
        assert_eq!(multibyte_prefix.len(), MAX_SYMBOL_PREFIX_BYTES);
        for (key, name) in [
            ("k_mb_exact", multibyte_prefix.clone()),
            ("k_mb_tail", format!("{multibyte_prefix}tail")),
        ] {
            add_symbol(&mut store, "l1", key, "c", &name, "function", None);
        }

        // Re-loading the same (scheme,key) updates metadata in place and never
        // creates a second symbol id.
        let reload_id = add_symbol(
            &mut store,
            "l1",
            "k_reload",
            "c",
            "reload_name",
            "function",
            None,
        );
        let reload_id_again = add_symbol(
            &mut store,
            "l1",
            "k_reload",
            "c",
            "reload_name",
            "function",
            Some("Reloaded"),
        );
        assert_eq!(reload_id, reload_id_again);
        // External placeholder identity without a symbol_locations row.
        orphan_id = store.upsert_external_symbol("scip", "ext_orphan").unwrap();
    }
    let searcher = Searcher::open_generation(Path::new(""), idx, &gen).unwrap();
    let all = all_symbol_entries(searcher.store());
    assert_eq!(
        all.iter()
            .filter(|entry| entry.name == "reload_name")
            .count(),
        1,
        "same identity reload must not duplicate candidates"
    );
    assert_eq!(
        all.iter().filter(|entry| entry.name == "dup").count(),
        25,
        "same-name distinct identities must all be retained"
    );
    assert!(all.iter().any(|entry| entry.symbol_id == orphan_id));
    (gen, searcher, all)
}

fn request_for(limit: Option<usize>, cursor: Option<&str>) -> SymbolPrefixPageRequest {
    match (limit, cursor) {
        (Some(limit), Some(token)) => SymbolPrefixPageRequest::with_cursor(limit, token),
        (None, Some(token)) => {
            SymbolPrefixPageRequest::with_cursor(DEFAULT_SYMBOL_PREFIX_LIMIT, token)
        }
        (Some(limit), None) => SymbolPrefixPageRequest::first_page(limit),
        (None, None) => SymbolPrefixPageRequest::default(),
    }
}

fn assert_page_work_invariants(
    page: &xref_index::search::SymbolPrefixPage,
    limit: usize,
    continuation: bool,
    expected_len: usize,
    expected_truncated: bool,
    label: &str,
) {
    let work = &page.work;
    assert_eq!(work.algorithm, SYMBOL_PREFIX_PAGE_ALGORITHM, "{label}");
    assert_eq!(
        work.cursor_version, SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
        "{label}"
    );
    assert_eq!(work.limit, limit, "{label}");
    assert_eq!(work.continuation, continuation, "{label}");
    assert_eq!(work.entries_returned, page.entries.len(), "{label}");
    assert_eq!(work.entries_returned, expected_len, "{label}");
    assert_eq!(
        work.candidate_rows_accessed,
        expected_len + usize::from(expected_truncated),
        "{label} candidate rows must match returned entries plus at most one lookahead"
    );
    assert!(
        work.candidate_rows_accessed <= limit + 1,
        "{label} candidate rows must be independently capped at limit+1"
    );
    assert_eq!(
        work.same_name_rows_accessed + work.range_rows_accessed,
        work.candidate_rows_accessed,
        "{label}"
    );
    assert!(
        work.same_name_rows_accessed <= limit + 1,
        "{label} same-name segment hard cap"
    );
    assert!(
        work.range_rows_accessed <= limit + 1,
        "{label} range segment hard cap"
    );
    assert_eq!(
        work.sqlite_vm_steps,
        work.cursor_key_lookup_sqlite_vm_steps
            + work.same_name_sqlite_vm_steps
            + work.range_sqlite_vm_steps,
        "{label}"
    );
    assert!(work.sqlite_vm_steps > 0, "{label}");
    if continuation {
        assert_eq!(work.cursor_key_lookup_probes, 1, "{label}");
        assert_eq!(work.cursor_key_lookup_rows_accessed, 1, "{label}");
        assert!(work.cursor_key_lookup_sqlite_vm_steps > 0, "{label}");
        assert_eq!(work.same_name_seek_probes, 1, "{label}");
        assert!(work.same_name_sqlite_vm_steps > 0, "{label}");
        let range_expected = !(expected_truncated && work.same_name_rows_accessed == limit + 1);
        assert_eq!(
            work.range_seek_probes,
            usize::from(range_expected),
            "{label} range segment must run only when the same-name segment did not fill the page"
        );
    } else {
        assert_eq!(work.cursor_key_lookup_probes, 0, "{label}");
        assert_eq!(work.cursor_key_lookup_rows_accessed, 0, "{label}");
        assert_eq!(work.cursor_key_lookup_sqlite_vm_steps, 0, "{label}");
        assert_eq!(work.same_name_seek_probes, 0, "{label}");
        assert_eq!(work.same_name_rows_accessed, 0, "{label}");
        assert_eq!(work.same_name_sqlite_vm_steps, 0, "{label}");
        assert_eq!(work.range_seek_probes, 1, "{label}");
        assert_eq!(
            work.range_rows_accessed, work.candidate_rows_accessed,
            "{label}"
        );
        assert!(work.range_sqlite_vm_steps > 0, "{label}");
    }
    if work.range_seek_probes == 0 {
        assert_eq!(work.range_rows_accessed, 0, "{label}");
        assert_eq!(work.range_sqlite_vm_steps, 0, "{label}");
    } else {
        assert!(work.range_sqlite_vm_steps > 0, "{label}");
    }
}

fn traverse_all(
    searcher: &Searcher,
    pin: &str,
    all: &[SymbolPrefixEntry],
    prefix: &str,
    limit_opt: Option<usize>,
    label: &str,
) -> Vec<SymbolPrefixEntry> {
    let limit = limit_opt.unwrap_or(DEFAULT_SYMBOL_PREFIX_LIMIT);
    let oracle = oracle_matching(all, prefix);
    let mut collected = Vec::with_capacity(oracle.len());
    let mut cursor: Option<String> = None;
    let mut seen_cursors: HashSet<String> = HashSet::new();
    let mut previous_last: Option<(String, i64)> = None;
    let mut pages = 0usize;
    loop {
        pages += 1;
        assert!(pages <= 2000, "{label}: page loop runaway");
        let request = request_for(limit_opt, cursor.as_deref());
        let page = searcher
            .symbol_name_prefix_page(pin, prefix, request)
            .unwrap_or_else(|error| {
                panic!("{label} prefix={prefix:?} limit={limit} cursor={cursor:?}: {error}")
            });
        assert_eq!(page.snapshot_id, pin, "{label}");
        assert_eq!(page.prefix, prefix, "{label}");
        assert_eq!(page.limit, limit, "{label}");
        let remaining = oracle.len() - collected.len();
        let expected_len = remaining.min(limit);
        let expected_truncated = remaining > limit;
        let start = collected.len();
        assert_eq!(
            page.entries,
            oracle[start..start + expected_len],
            "{label} prefix={prefix:?} limit={limit} page={pages}"
        );
        assert_eq!(
            page.outcome,
            if expected_truncated {
                SymbolPrefixPageOutcome::Truncated
            } else {
                SymbolPrefixPageOutcome::Exhausted
            },
            "{label}"
        );
        assert_eq!(
            page.next_cursor.is_some(),
            expected_truncated,
            "{label} next_cursor iff truncated"
        );
        assert_page_work_invariants(
            &page,
            limit,
            cursor.is_some(),
            expected_len,
            expected_truncated,
            label,
        );
        if let Some((previous_name, previous_id)) = &previous_last {
            if let Some(first) = page.entries.first() {
                let ordering = previous_name
                    .as_bytes()
                    .cmp(first.name.as_bytes())
                    .then(previous_id.cmp(&first.symbol_id));
                assert_eq!(
                    ordering,
                    std::cmp::Ordering::Less,
                    "{label} page boundary keys must strictly advance"
                );
            }
        }
        for pair in page.entries.windows(2) {
            let ordering = pair[0]
                .name
                .as_bytes()
                .cmp(pair[1].name.as_bytes())
                .then(pair[0].symbol_id.cmp(&pair[1].symbol_id));
            assert_eq!(
                ordering,
                std::cmp::Ordering::Less,
                "{label} (name bytes, symbol_id) must strictly increase within a page"
            );
        }
        if let Some(last) = page.entries.last() {
            previous_last = Some((last.name.clone(), last.symbol_id));
        }
        if let Some(token) = &page.next_cursor {
            assert!(token.is_ascii(), "{label}");
            assert!(!token.is_empty(), "{label}");
            assert!(
                token.len() <= MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES,
                "{label} cursor must stay bounded"
            );
            assert!(
                seen_cursors.insert(token.clone()),
                "{label} continuation cursor must not cycle"
            );
        }
        collected.extend(page.entries);
        if expected_truncated {
            cursor = page.next_cursor;
            assert!(cursor.is_some(), "{label}");
        } else {
            assert!(page.next_cursor.is_none(), "{label}");
            assert!(pages * limit >= oracle.len(), "{label}");
            break;
        }
    }
    assert_eq!(
        collected, oracle,
        "{label} full traversal must equal oracle"
    );
    collected
}

#[test]
fn symbol_prefix_page_matches_full_oracle_for_duplicates_unicode_boundaries_and_limits() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let (pin, searcher, all) = setup_rich_fixture(root.path(), idx.path());

    let ascii_prefix = "x".repeat(MAX_SYMBOL_PREFIX_BYTES);
    let multibyte_prefix = format!("{}a", "中".repeat(1365));
    let prefixes = [
        "seed",
        "alpha",
        "Alpha",
        "ALPHA",
        "al",
        "Al",
        "alph",
        "alpha%_",
        "alphabet",
        "alphb",
        "%_",
        "%",
        "a_b",
        "a%b",
        "ax",
        "star*",
        "star",
        "foo+",
        "operator",
        "caf",
        "caf\u{e9}",
        "cafe\u{0301}",
        "cafe",
        "中文",
        "中文名",
        "中文 空格",
        "中文%_",
        "  spaces  ",
        "reload",
        "ext_orphan",
        "no_such_prefix",
        "dup",
        "du",
        "duo",
        "duq",
        "dupz",
        "emoji\u{1f600}",
        "emoji\u{1f601}",
        "emoji",
        "max\u{10fffe}",
        "max\u{10ffff}",
        "max\u{10ffff}\u{10ffff}",
        "\u{10fffe}",
        "\u{10ffff}",
        "\u{10ffff}\u{10ffff}",
        "\u{10ffff}\u{10ffff}\u{10ffff}",
        ascii_prefix.as_str(),
        multibyte_prefix.as_str(),
    ];

    for prefix in prefixes {
        for limit in [None, Some(1), Some(7), Some(20), Some(100)] {
            traverse_all(
                &searcher,
                &pin,
                &all,
                prefix,
                limit,
                &format!("oracle prefix={prefix:?} limit={limit:?}"),
            );
        }
    }

    // Default limit is 20; exact K/K+1 and same-name identity semantics match
    // the legacy #102 Top-K first page.
    let default_page = searcher
        .symbol_name_prefix_page(&pin, "dup", SymbolPrefixPageRequest::default())
        .unwrap();
    assert_eq!(default_page.limit, DEFAULT_SYMBOL_PREFIX_LIMIT);
    assert_eq!(default_page.entries.len(), 20);
    assert_eq!(default_page.outcome, SymbolPrefixPageOutcome::Truncated);
    assert!(default_page.next_cursor.is_some());
    assert_eq!(default_page.work.candidate_rows_accessed, 21);
    let all_dup = oracle_matching(&all, "dup");
    assert_eq!(all_dup.len(), 25 + 1);
    assert_eq!(
        all_dup
            .iter()
            .filter(|entry| entry.name == "dup")
            .map(|entry| entry.symbol_id)
            .collect::<HashSet<_>>()
            .len(),
        25,
        "equal-name identities must not be merged"
    );
    let mut collected = default_page.entries.clone();
    let mut cursor = default_page.next_cursor.clone();
    while let Some(token) = cursor {
        let page = searcher
            .symbol_name_prefix_page(&pin, "dup", SymbolPrefixPageRequest::with_cursor(20, token))
            .unwrap();
        collected.extend(page.entries);
        assert_eq!(
            page.outcome == SymbolPrefixPageOutcome::Truncated,
            page.next_cursor.is_some()
        );
        cursor = page.next_cursor;
    }
    assert_eq!(collected, all_dup);
    assert!(collected.iter().all(|entry| entry.name != "du"));
    assert!(collected.iter().all(|entry| entry.name != "duo"));
    assert!(collected.iter().all(|entry| entry.name != "duq"));
    assert!(collected.iter().any(|entry| entry.name == "dupz"));
    let alpha_first = searcher
        .symbol_name_prefix_page(&pin, "alpha", SymbolPrefixPageRequest::first_page(100))
        .unwrap();
    assert!(alpha_first
        .entries
        .iter()
        .all(|entry| entry.name != "alph" && entry.name != "alphb" && entry.name != "Alpha"));
    let emoji_first = searcher
        .symbol_name_prefix_page(
            &pin,
            "emoji\u{1f600}",
            SymbolPrefixPageRequest::first_page(100),
        )
        .unwrap();
    assert!(emoji_first
        .entries
        .iter()
        .all(|entry| entry.name != "emoji\u{1f601}"));
    let max_neighbor = searcher
        .symbol_name_prefix_page(&pin, "\u{10fffe}", SymbolPrefixPageRequest::first_page(100))
        .unwrap();
    assert!(max_neighbor
        .entries
        .iter()
        .all(|entry| entry.name != "\u{10ffff}"));

    assert_eq!(default_page.entries[0].scheme, "scip");
    assert_eq!(default_page.entries[0].kind, "external");
    assert_eq!(default_page.entries[0].container.as_deref(), Some("ns"));
    assert_eq!(default_page.entries[1].lang, "cpp");
    assert_eq!(default_page.entries[1].kind, "method");
    assert_eq!(
        default_page.entries[1].container.as_deref(),
        Some("ClassDup")
    );

    // Literal case-sensitive byte prefix; wildcard characters and NFC/NFD are
    // ordinary raw bytes (no trim/fold/normalization/glob).
    let pct = searcher
        .symbol_name_prefix_page(&pin, "%_", SymbolPrefixPageRequest::first_page(10))
        .unwrap();
    assert_eq!(
        pct.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["%_literal", "%_next"]
    );
    let under = searcher
        .symbol_name_prefix_page(&pin, "a_b", SymbolPrefixPageRequest::first_page(10))
        .unwrap();
    assert_eq!(
        under
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a_b"]
    );
    let star = searcher
        .symbol_name_prefix_page(&pin, "star*", SymbolPrefixPageRequest::first_page(10))
        .unwrap();
    assert_eq!(
        star.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["star*name"]
    );
    let lower = searcher
        .symbol_name_prefix_page(&pin, "al", SymbolPrefixPageRequest::first_page(100))
        .unwrap();
    assert!(lower.entries.iter().all(|entry| entry.name != "Alpha"));
    assert!(lower.entries.iter().all(|entry| entry.name != "ALPHA"));
    let nfc = searcher
        .symbol_name_prefix_page(&pin, "caf\u{e9}", SymbolPrefixPageRequest::first_page(10))
        .unwrap();
    assert_eq!(
        nfc.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["caf\u{e9}"]
    );
    let nfd_prefix = searcher
        .symbol_name_prefix_page(
            &pin,
            "cafe\u{0301}",
            SymbolPrefixPageRequest::first_page(10),
        )
        .unwrap();
    assert_eq!(
        nfd_prefix
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["cafe\u{0301}"]
    );
    let cafe = searcher
        .symbol_name_prefix_page(&pin, "cafe", SymbolPrefixPageRequest::first_page(10))
        .unwrap();
    assert!(cafe.entries.iter().all(|entry| entry.name != "caf\u{e9}"));
    assert!(cafe
        .entries
        .iter()
        .any(|entry| entry.name == "cafe\u{0301}"));

    // Orphan/external identity without a location row is returned as a
    // candidate identity; candidates are not filtered by navigability.
    let orphan = searcher
        .symbol_name_prefix_page(&pin, "ext_orphan", SymbolPrefixPageRequest::first_page(10))
        .unwrap();
    assert_eq!(orphan.entries.len(), 1);
    let expected_orphan_id = all
        .iter()
        .find(|entry| entry.name == "ext_orphan")
        .unwrap()
        .symbol_id;
    assert_eq!(orphan.entries[0].symbol_id, expected_orphan_id);
    assert_eq!(orphan.entries[0].name, "ext_orphan");
    assert_eq!(orphan.entries[0].scheme, "scip");
    assert_eq!(orphan.entries[0].kind, "external");
    assert_eq!(orphan.entries[0].lang, "");
    assert_eq!(orphan.entries[0].container, None);
    let location_count: i64 = searcher
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1",
            params![orphan.entries[0].symbol_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(location_count, 0);

    // Non-matching first page is a proven empty Exhausted page.
    let empty = searcher
        .symbol_name_prefix_page(&pin, "no_such_prefix", SymbolPrefixPageRequest::default())
        .unwrap();
    assert!(empty.entries.is_empty());
    assert_eq!(empty.outcome, SymbolPrefixPageOutcome::Exhausted);
    assert!(empty.next_cursor.is_none());
    assert_eq!(empty.work.candidate_rows_accessed, 0);
    assert_eq!(empty.work.entries_returned, 0);
    assert_eq!(empty.work.range_seek_probes, 1);

    // Legacy #102 Top-K parity on the same fixed snapshot and inputs.
    for prefix in [
        "dup",
        "alpha",
        "al",
        "caf\u{e9}",
        "cafe",
        "max\u{10ffff}",
        "\u{10ffff}",
        "no_such_prefix",
        ascii_prefix.as_str(),
    ] {
        for limit in [None, Some(1), Some(7), Some(20), Some(100)] {
            let top_k = searcher
                .symbol_name_prefix_top_k(&pin, prefix, limit)
                .unwrap();
            let request = request_for(limit, None);
            let page = searcher
                .symbol_name_prefix_page(&pin, prefix, request)
                .unwrap();
            assert_eq!(page.entries, top_k.entries, "parity prefix={prefix:?}");
            assert_eq!(page.limit, top_k.limit);
            assert_eq!(page.snapshot_id, top_k.snapshot_id);
            assert_eq!(page.prefix, top_k.prefix);
            assert_eq!(
                page.outcome == SymbolPrefixPageOutcome::Truncated,
                top_k.truncated
            );
            assert_eq!(page.next_cursor.is_some(), top_k.truncated);
            assert_eq!(
                page.work.candidate_rows_accessed,
                top_k.work.candidate_rows_accessed
            );
            assert_eq!(page.work.entries_returned, top_k.work.entries_returned);
        }
    }

    // Invalid limits and prefixes are typed errors, never clamped.
    for bad_limit in [0usize, MAX_SYMBOL_PREFIX_LIMIT + 1] {
        assert_eq!(
            searcher
                .symbol_name_prefix_page(
                    &pin,
                    "dup",
                    SymbolPrefixPageRequest::first_page(bad_limit)
                )
                .unwrap_err(),
            SymbolPrefixPageError::InvalidLimit {
                limit: bad_limit,
                max: MAX_SYMBOL_PREFIX_LIMIT,
            }
        );
    }
    for bad in ["", "alpha\0x"] {
        assert!(matches!(
            searcher.symbol_name_prefix_page(&pin, bad, SymbolPrefixPageRequest::default()),
            Err(SymbolPrefixPageError::InvalidPrefix { .. })
        ));
    }
    assert!(matches!(
        searcher.symbol_name_prefix_page(
            &pin,
            &"x".repeat(MAX_SYMBOL_PREFIX_BYTES + 1),
            SymbolPrefixPageRequest::default(),
        ),
        Err(SymbolPrefixPageError::InvalidPrefix { .. })
    ));
    assert!(matches!(
        searcher.symbol_name_prefix_page(
            &pin,
            &"中".repeat(1366),
            SymbolPrefixPageRequest::default(),
        ),
        Err(SymbolPrefixPageError::InvalidPrefix { .. })
    ));
    let max_len = searcher
        .symbol_name_prefix_page(
            &pin,
            &"x".repeat(MAX_SYMBOL_PREFIX_BYTES),
            SymbolPrefixPageRequest::first_page(10),
        )
        .unwrap();
    assert_eq!(max_len.entries.len(), 4);
    assert_eq!(max_len.outcome, SymbolPrefixPageOutcome::Exhausted);
    assert_eq!(
        max_len
            .entries
            .iter()
            .map(|entry| entry.name.len())
            .max()
            .unwrap(),
        MAX_SYMBOL_PREFIX_BYTES + 5000
    );

    // Wrong/empty explicit pin is checked before limit/prefix/cursor.
    for wrong in [
        String::new(),
        "wrong-snapshot-pin".to_string(),
        format!("{pin}-other"),
    ] {
        assert_eq!(
            searcher
                .symbol_name_prefix_page(&wrong, "dup", SymbolPrefixPageRequest::first_page(0),)
                .unwrap_err(),
            SymbolPrefixPageError::SnapshotMismatch {
                requested: wrong,
                loaded: pin.clone(),
            }
        );
    }
}

#[test]
fn cursor_replay_page_size_changes_empty_tail_and_validation_order_are_explicit() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let (pin, searcher, all) = setup_rich_fixture(root.path(), idx.path());
    let oracle_dup = oracle_matching(&all, "dup");
    assert_eq!(oracle_dup.len(), 26);

    let first = searcher
        .symbol_name_prefix_page(&pin, "dup", SymbolPrefixPageRequest::first_page(7))
        .unwrap();
    assert_eq!(first.entries, oracle_dup[..7]);
    assert_eq!(first.outcome, SymbolPrefixPageOutcome::Truncated);
    let token = first.next_cursor.clone().unwrap();
    assert!(token.is_ascii());
    assert!(token.len() <= MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES);

    // Replaying an old page/cursor is deterministic and never resets or
    // silently re-pins state.
    let second = searcher
        .symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(7, token.clone()),
        )
        .unwrap();
    assert_eq!(second.entries, oracle_dup[7..14]);
    assert_eq!(second.outcome, SymbolPrefixPageOutcome::Truncated);
    let replay = searcher
        .symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(7, token.clone()),
        )
        .unwrap();
    assert_eq!(replay, second, "same cursor/limit replay must be stable");
    let first_replay = searcher
        .symbol_name_prefix_page(&pin, "dup", SymbolPrefixPageRequest::first_page(7))
        .unwrap();
    assert_eq!(first_replay, first);
    assert_eq!(
        searcher
            .symbol_name_prefix_page(
                &pin,
                "dup",
                SymbolPrefixPageRequest {
                    cursor: Some(token.clone()),
                    ..Default::default()
                }
            )
            .unwrap()
            .limit,
        DEFAULT_SYMBOL_PREFIX_LIMIT
    );

    // The cursor is a position, not a page count: changing page size continues
    // strictly after the same key (no auto-skip and no automatic restart).
    let smaller = searcher
        .symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(5, token.clone()),
        )
        .unwrap();
    assert_eq!(smaller.limit, 5);
    assert_eq!(smaller.entries, oracle_dup[7..12]);
    assert_eq!(smaller.outcome, SymbolPrefixPageOutcome::Truncated);
    assert_ne!(smaller.next_cursor.as_deref(), Some(token.as_str()));
    let larger = searcher
        .symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(20, token.clone()),
        )
        .unwrap();
    assert_eq!(larger.entries, oracle_dup[7..26]);
    assert_eq!(larger.outcome, SymbolPrefixPageOutcome::Exhausted);
    assert!(larger.next_cursor.is_none());
    let replay_after_progress = searcher
        .symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(7, token.clone()),
        )
        .unwrap();
    assert_eq!(replay_after_progress, second);

    // A valid continuation key at the final identity yields an empty
    // Exhausted tail page (no remaining hits after the resume key).
    let last = oracle_dup.last().unwrap();
    let tail_token = forge_cursor(&pin, "dup", last.symbol_id, &last.name);
    let tail = searcher
        .symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(7, tail_token),
        )
        .unwrap();
    assert!(tail.entries.is_empty());
    assert_eq!(tail.outcome, SymbolPrefixPageOutcome::Exhausted);
    assert!(tail.next_cursor.is_none());
    assert_page_work_invariants(&tail, 7, true, 0, false, "empty continuation tail");
    assert_eq!(tail.work.candidate_rows_accessed, 0);
    assert_eq!(tail.work.same_name_rows_accessed, 0);
    assert_eq!(tail.work.range_rows_accessed, 0);
    assert_eq!(tail.work.same_name_seek_probes, 1);
    assert_eq!(tail.work.range_seek_probes, 1);

    // Validation priority: explicit pin -> limit -> prefix -> cursor.
    assert_eq!(
        searcher
            .symbol_name_prefix_page("wrong", "", SymbolPrefixPageRequest::first_page(0))
            .unwrap_err(),
        SymbolPrefixPageError::SnapshotMismatch {
            requested: "wrong".to_string(),
            loaded: pin.clone(),
        }
    );
    assert_eq!(
        searcher
            .symbol_name_prefix_page(&pin, "", SymbolPrefixPageRequest::first_page(0))
            .unwrap_err(),
        SymbolPrefixPageError::InvalidLimit {
            limit: 0,
            max: MAX_SYMBOL_PREFIX_LIMIT,
        }
    );
    assert_eq!(
        searcher
            .symbol_name_prefix_page(
                &pin,
                "dup",
                SymbolPrefixPageRequest::first_page(MAX_SYMBOL_PREFIX_LIMIT + 1),
            )
            .unwrap_err(),
        SymbolPrefixPageError::InvalidLimit {
            limit: MAX_SYMBOL_PREFIX_LIMIT + 1,
            max: MAX_SYMBOL_PREFIX_LIMIT,
        }
    );
    assert_eq!(
        searcher
            .symbol_name_prefix_page(
                &pin,
                "dup",
                SymbolPrefixPageRequest::with_cursor(0, "not-a-cursor"),
            )
            .unwrap_err(),
        SymbolPrefixPageError::InvalidLimit {
            limit: 0,
            max: MAX_SYMBOL_PREFIX_LIMIT,
        }
    );
    assert!(matches!(
        searcher.symbol_name_prefix_page(
            &pin,
            "",
            SymbolPrefixPageRequest::with_cursor(7, "not-a-cursor"),
        ),
        Err(SymbolPrefixPageError::InvalidPrefix { .. })
    ));

    // Malformed/tampered/oversized/unsupported-version cursors are typed.
    let wrong_version = format!("spp2{}", &token[4..]);
    assert_eq!(
        searcher
            .symbol_name_prefix_page(
                &pin,
                "dup",
                SymbolPrefixPageRequest::with_cursor(7, wrong_version),
            )
            .unwrap_err(),
        SymbolPrefixPageError::UnsupportedCursorVersion {
            version: "spp2".to_string(),
        }
    );
    let mut tampered = token.clone();
    let last_char = tampered.pop().unwrap();
    tampered.push(if last_char == '0' { '1' } else { '0' });
    for (label, bad) in [
        ("empty".to_string(), String::new()),
        ("space".to_string(), " ".to_string()),
        ("non_ascii".to_string(), "spp1.é".to_string()),
        ("not_a_cursor".to_string(), "not-a-cursor".to_string()),
        ("tampered_checksum".to_string(), tampered),
        ("appended".to_string(), format!("{token}0")),
        (
            "overlong".to_string(),
            format!("spp1.{}", "0".repeat(MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES)),
        ),
        (
            "bad_version_prefix".to_string(),
            format!("spq1{}", &token[4..]),
        ),
        ("field_count".to_string(), "spp1.a.b".to_string()),
        (
            "invalid_pin_hex".to_string(),
            forge_cursor_raw(&pin, "dup", "nid1", "1", &"0".repeat(64))
                .replace(&encode_hex(pin.as_bytes()), "zz"),
        ),
        (
            "invalid_pin_utf8".to_string(),
            forge_cursor_raw(&pin, "dup", "nid1", "1", &"0".repeat(64))
                .replace(&encode_hex(pin.as_bytes()), "ff"),
        ),
        (
            "noncanonical_id_leading_zero".to_string(),
            forge_cursor_raw(&pin, "dup", "nid1", "007", &"0".repeat(64)),
        ),
        (
            "noncanonical_id_plus".to_string(),
            forge_cursor_raw(&pin, "dup", "nid1", "+7", &"0".repeat(64)),
        ),
        (
            "noncanonical_id_negative_zero".to_string(),
            forge_cursor_raw(&pin, "dup", "nid1", "-0", &"0".repeat(64)),
        ),
        (
            "id_overflow".to_string(),
            forge_cursor_raw(
                &pin,
                "dup",
                "nid1",
                "999999999999999999999999999999",
                &"0".repeat(64),
            ),
        ),
        (
            "bad_sort".to_string(),
            forge_cursor_raw(&pin, "dup", "nid2", "1", &"0".repeat(64)),
        ),
        (
            "bad_name_hash".to_string(),
            forge_cursor_raw(&pin, "dup", "nid1", "1", "zz"),
        ),
        (
            "valid_checksum_invalid_pin_hex".to_string(),
            forge_cursor_raw_parts(
                "zz",
                blake3::hash(b"dup").to_hex().as_ref(),
                "nid1",
                "1",
                &"0".repeat(64),
            ),
        ),
        (
            "valid_checksum_invalid_pin_utf8".to_string(),
            forge_cursor_raw_parts(
                "ff",
                blake3::hash(b"dup").to_hex().as_ref(),
                "nid1",
                "1",
                &"0".repeat(64),
            ),
        ),
        (
            "valid_checksum_bad_prefix_hash".to_string(),
            forge_cursor_raw_parts(
                &encode_hex(pin.as_bytes()),
                "zz",
                "nid1",
                "1",
                &"0".repeat(64),
            ),
        ),
    ] {
        match searcher.symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(7, bad),
        ) {
            Err(SymbolPrefixPageError::InvalidCursor { .. }) => {}
            other => panic!("{label}: expected InvalidCursor, got {other:?}"),
        }
    }

    // Valid-checksum cursor binding failures: exact pin, exact prefix bytes,
    // and decoded key lookup/existence/hash/prefix checks.
    assert_eq!(
        searcher
            .symbol_name_prefix_page(
                &pin,
                "dup",
                SymbolPrefixPageRequest::with_cursor(
                    7,
                    forge_cursor("other-snapshot", "dup", 1, "dup"),
                ),
            )
            .unwrap_err(),
        SymbolPrefixPageError::CursorSnapshotMismatch {
            requested: "other-snapshot".to_string(),
            loaded: pin.clone(),
        }
    );
    assert_eq!(
        searcher
            .symbol_name_prefix_page(
                &pin,
                "dup",
                SymbolPrefixPageRequest::with_cursor(7, forge_cursor(&pin, "alpha", 1, "alpha"),),
            )
            .unwrap_err(),
        SymbolPrefixPageError::CursorPrefixMismatch
    );
    assert_eq!(
        searcher
            .symbol_name_prefix_page(
                &pin,
                "dup",
                SymbolPrefixPageRequest::with_cursor(
                    7,
                    forge_cursor(&pin, "caf\u{e9}", 1, "caf\u{e9}"),
                ),
            )
            .unwrap_err(),
        SymbolPrefixPageError::CursorPrefixMismatch
    );
    assert_eq!(
        searcher
            .symbol_name_prefix_page(
                &pin,
                "cafe",
                SymbolPrefixPageRequest::with_cursor(
                    7,
                    forge_cursor(&pin, "cafe\u{0301}", 1, "cafe\u{0301}"),
                ),
            )
            .unwrap_err(),
        SymbolPrefixPageError::CursorPrefixMismatch
    );

    let max_id = all.iter().map(|entry| entry.symbol_id).max().unwrap();
    assert!(matches!(
        searcher.symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(
                7,
                forge_cursor(&pin, "dup", max_id + 10_000, "dup"),
            ),
        ),
        Err(SymbolPrefixPageError::InvalidCursorKey { .. })
    ));
    let dup_id = oracle_dup[0].symbol_id;
    assert!(matches!(
        searcher.symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(
                7,
                forge_cursor(&pin, "dup", dup_id, "not-the-same-name"),
            ),
        ),
        Err(SymbolPrefixPageError::InvalidCursorKey { .. })
    ));
    let alpha = oracle_matching(&all, "alpha");
    let alpha_id = alpha[0].symbol_id;
    assert!(matches!(
        searcher.symbol_name_prefix_page(
            &pin,
            "dup",
            SymbolPrefixPageRequest::with_cursor(
                7,
                forge_cursor(&pin, "dup", alpha_id, &alpha[0].name),
            ),
        ),
        Err(SymbolPrefixPageError::InvalidCursorKey { .. })
    ));
    assert!(matches!(
        searcher.symbol_name_prefix_page(
            &pin,
            "alpha",
            SymbolPrefixPageRequest::with_cursor(7, forge_cursor(&pin, "alpha", dup_id, "dup"),),
        ),
        Err(SymbolPrefixPageError::InvalidCursorKey { .. })
    ));
}

fn run_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(
        root,
        &["config", "user.email", "symbol-prefix-page@example.test"],
    );
    run_git(root, &["config", "user.name", "Symbol Prefix Page Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
}

#[test]
fn symbol_prefix_page_real_git_generations_keep_pins_cursors_and_incremental_changes_isolated() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    init_git_repo(root.path());
    fs::write(
        root.path().join("a.c"),
        "int alpha_old(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("b.c"),
        "int alpha_remove(void) { return 3; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("c.c"),
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\n",
    )
    .unwrap();
    for index in 0..5 {
        fs::write(
            root.path().join(format!("dup{index}.c")),
            format!("int alpha_dup(void) {{ return {index}; }}\n"),
        )
        .unwrap();
    }
    run_git(root.path(), &["add", "-A"]);
    run_git(root.path(), &["commit", "-q", "-m", "generation A"]);
    let gen_a = build_minimal_index(root.path(), idx.path());
    let old = Searcher::open_generation(root.path(), idx.path(), &gen_a).unwrap();
    let all_old = all_symbol_entries(old.store());
    assert!(
        oracle_matching(&all_old, "alpha_dup").len() >= 2,
        "real fixture should have multiple same-name alpha_dup identities"
    );

    // Continuation state produced on snapshot A before B exists.
    let a_first = old
        .symbol_name_prefix_page(&gen_a, "alpha", SymbolPrefixPageRequest::first_page(1))
        .unwrap();
    assert_eq!(a_first.outcome, SymbolPrefixPageOutcome::Truncated);
    let a_token = a_first.next_cursor.clone().unwrap();
    let a_second = old
        .symbol_name_prefix_page(
            &gen_a,
            "alpha",
            SymbolPrefixPageRequest::with_cursor(1, a_token.clone()),
        )
        .unwrap();
    assert_eq!(a_second.entries, oracle_matching(&all_old, "alpha")[1..2]);
    traverse_all(
        &old,
        &gen_a,
        &all_old,
        "alpha",
        Some(1),
        "git A alpha limit1",
    );
    traverse_all(
        &old,
        &gen_a,
        &all_old,
        "alpha",
        Some(7),
        "git A alpha limit7",
    );
    traverse_all(
        &old,
        &gen_a,
        &all_old,
        "alpha_dup",
        Some(1),
        "git A alpha_dup limit1",
    );

    // Incremental generation B: add/rename/remove symbols plus dirty worktree.
    fs::write(
        root.path().join("a.c"),
        "int alpha_new(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("b.c"),
        "int beta_only(void) { return 3; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("c.c"),
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\nint alpha_added(void) { return 6; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("dup5.c"),
        "int alpha_dup(void) { return 5; }\n",
    )
    .unwrap();
    run_git(root.path(), &["add", "-A"]);
    run_git(
        root.path(),
        &["commit", "-q", "-m", "generation B add/rename/remove"],
    );
    let gen_b = build_minimal_index(root.path(), idx.path());
    assert_ne!(gen_a, gen_b);
    let new = Searcher::open_generation(root.path(), idx.path(), &gen_b).unwrap();
    let all_new = all_symbol_entries(new.store());
    traverse_all(
        &new,
        &gen_b,
        &all_new,
        "alpha",
        Some(1),
        "git B alpha limit1",
    );
    traverse_all(
        &new,
        &gen_b,
        &all_new,
        "alpha",
        Some(7),
        "git B alpha limit7",
    );
    traverse_all(
        &new,
        &gen_b,
        &all_new,
        "alpha_dup",
        Some(1),
        "git B alpha_dup limit1",
    );
    let old_alpha = oracle_matching(&all_old, "alpha");
    let old_names: Vec<&str> = old_alpha.iter().map(|entry| entry.name.as_str()).collect();
    let new_alpha = oracle_matching(&all_new, "alpha");
    let new_names: Vec<&str> = new_alpha.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(
        old_names
            .iter()
            .filter(|name| **name == "alpha_dup")
            .count(),
        5
    );
    assert_eq!(
        new_names
            .iter()
            .filter(|name| **name == "alpha_dup")
            .count(),
        6
    );
    assert!(old_names.contains(&"alpha_old"));
    assert!(old_names.contains(&"alpha_remove"));
    assert!(old_names.contains(&"alpha_extra"));
    assert!(old_names.contains(&"alpha_keep"));
    assert!(new_names.contains(&"alpha_added"));
    assert!(new_names.contains(&"alpha_new"));
    assert!(!new_names.contains(&"alpha_old"));
    assert!(!new_names.contains(&"alpha_remove"));
    assert!(old_names.iter().all(|name| *name != "Alpha_case"));
    assert!(new_names.iter().all(|name| *name != "Alpha_case"));

    // Old snapshot A still answers pages after B is published, and its old
    // cursor replays identically.
    let old_second_again = old
        .symbol_name_prefix_page(
            &gen_a,
            "alpha",
            SymbolPrefixPageRequest::with_cursor(1, a_token.clone()),
        )
        .unwrap();
    assert_eq!(old_second_again, a_second);
    traverse_all(&old, &gen_a, &all_old, "alpha", Some(20), "git A after B");

    // Old pin/cursor are typed rejected, never re-pinned or restarted.
    assert_eq!(
        old.symbol_name_prefix_page(&gen_b, "alpha", SymbolPrefixPageRequest::default())
            .unwrap_err(),
        SymbolPrefixPageError::SnapshotMismatch {
            requested: gen_b.clone(),
            loaded: gen_a.clone(),
        }
    );
    assert_eq!(
        new.symbol_name_prefix_page(
            &gen_b,
            "alpha",
            SymbolPrefixPageRequest::with_cursor(1, a_token.clone()),
        )
        .unwrap_err(),
        SymbolPrefixPageError::CursorSnapshotMismatch {
            requested: gen_a.clone(),
            loaded: gen_b.clone(),
        }
    );
    assert_eq!(
        new.symbol_name_prefix_page(
            &gen_a,
            "alpha",
            SymbolPrefixPageRequest::with_cursor(1, a_token.clone()),
        )
        .unwrap_err(),
        SymbolPrefixPageError::SnapshotMismatch {
            requested: gen_a.clone(),
            loaded: gen_b.clone(),
        }
    );
    assert_eq!(
        new.symbol_name_prefix_page(
            &gen_b,
            "alpha",
            SymbolPrefixPageRequest::with_cursor(1, forge_cursor(&gen_a, "alpha", 1, "alpha"),),
        )
        .unwrap_err(),
        SymbolPrefixPageError::CursorSnapshotMismatch {
            requested: gen_a.clone(),
            loaded: gen_b.clone(),
        }
    );

    let current_b = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(current_b.snapshot_id(), gen_b);
    assert!(matches!(
        current_b.symbol_name_prefix_page(&gen_a, "alpha", SymbolPrefixPageRequest::default()),
        Err(SymbolPrefixPageError::SnapshotMismatch { .. })
    ));
    traverse_all(
        &current_b,
        &gen_b,
        &all_new,
        "alpha",
        Some(7),
        "current B alpha limit7",
    );

    // Dirty worktree after B must not leak into either fixed snapshot.
    fs::write(
        root.path().join("dirty.c"),
        "int alpha_dirty(void) { return 9; }\n",
    )
    .unwrap();
    for (searcher, pin) in [(&old, &gen_a), (&new, &gen_b)] {
        let dirty = searcher
            .symbol_name_prefix_page(pin, "alpha_dirty", SymbolPrefixPageRequest::default())
            .unwrap();
        assert!(dirty.entries.is_empty());
        assert_eq!(dirty.outcome, SymbolPrefixPageOutcome::Exhausted);
        assert!(dirty.next_cursor.is_none());
    }

    // Legacy Store symbol substring behavior remains unchanged.
    assert!(!old
        .store()
        .search_symbols("alpha_old", 10, None)
        .unwrap()
        .is_empty());
    assert!(new
        .store()
        .search_symbols("alpha_old", 10, None)
        .unwrap()
        .is_empty());

    // Roll CURRENT back to A: reopen yields A and rejects pin B.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let reloaded = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(reloaded.snapshot_id(), gen_a);
    traverse_all(
        &reloaded,
        &gen_a,
        &all_old,
        "alpha",
        Some(7),
        "reloaded A alpha limit7",
    );
    assert!(matches!(
        reloaded.symbol_name_prefix_page(&gen_b, "alpha", SymbolPrefixPageRequest::default()),
        Err(SymbolPrefixPageError::SnapshotMismatch { .. })
    ));
}

const SCIP_FIXTURE_ROOT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tools/scip-fixture-cpp-dual"
);
const SCIP_ORIGIN_ALPHA: &str = "scip-clang@0.4.3+clang18.1.3+USE_ALPHA";
const SCIP_ORIGIN_BETA: &str = "scip-clang@0.4.3+clang18.1.3+USE_BETA";

fn scip_stage_sources(stage: &Path) {
    for rel in ["include/dual.hpp", "src/impl.cpp", "src/entry.cpp"] {
        let src = PathBuf::from(SCIP_FIXTURE_ROOT).join(rel);
        let text = fs::read_to_string(&src)
            .unwrap_or_else(|error| panic!("read {rel}: {error}"))
            .replace("\r\n", "\n");
        let dst = stage.join(rel);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(dst, text).unwrap();
    }
}

fn scip_patched_artifact(name: &str, stage: &Path) -> Vec<u8> {
    let bytes = fs::read(PathBuf::from(SCIP_FIXTURE_ROOT).join(name))
        .unwrap_or_else(|error| panic!("read committed artifact {name}: {error}"));
    let mut index = Index::parse_from_bytes(&bytes).expect("committed SCIP artifact decodes");
    index
        .metadata
        .as_mut()
        .expect("fixture metadata")
        .project_root = format!("file://{}", stage.display());
    index.write_to_bytes().unwrap()
}

fn scip_import_origin(index: &Path, scip_path: &Path, manifest_name: &str, origin: &str) -> String {
    let manifest = PathBuf::from(SCIP_FIXTURE_ROOT).join(manifest_name);
    let report = import_scip(&ScipImportOptions {
        index_dir: index.to_path_buf(),
        scip_path: scip_path.to_path_buf(),
        origin: origin.to_string(),
        strict: true,
        trusted: true,
        source_manifest: Some(manifest),
    })
    .unwrap();
    assert_eq!((report.covered, report.mismatched), (3, 0));
    report.generation
}

#[test]
fn symbol_prefix_page_real_scip_ab_snapshots_preserve_same_name_distinct_ids_and_pins() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    scip_stage_sources(&stage);
    build_index(&IndexOptions::new(&stage, idx.path())).unwrap();
    let alpha_scip = root.path().join("index-alpha.scip");
    let beta_scip = root.path().join("index-beta.scip");
    fs::write(
        &alpha_scip,
        scip_patched_artifact("index-alpha.scip", &stage),
    )
    .unwrap();
    fs::write(&beta_scip, scip_patched_artifact("index-beta.scip", &stage)).unwrap();

    let gen_a = scip_import_origin(
        idx.path(),
        &alpha_scip,
        "index-alpha.scip.source.json",
        SCIP_ORIGIN_ALPHA,
    );
    let searcher_a = Searcher::open_generation(root.path(), idx.path(), &gen_a).unwrap();
    let all_a = all_symbol_entries(searcher_a.store());
    let oracle_a = oracle_matching(&all_a, "choose");
    assert!(oracle_a.iter().any(|entry| entry.scheme == "scip"));
    traverse_all(
        &searcher_a,
        &gen_a,
        &all_a,
        "choose",
        Some(1),
        "scip A choose limit1",
    );

    let gen_b = scip_import_origin(
        idx.path(),
        &beta_scip,
        "index-beta.scip.source.json",
        SCIP_ORIGIN_BETA,
    );
    assert_ne!(gen_a, gen_b);
    let searcher_b = Searcher::open_generation(root.path(), idx.path(), &gen_b).unwrap();
    let all_b = all_symbol_entries(searcher_b.store());
    let scip_choose: Vec<SymbolPrefixEntry> = oracle_matching(&all_b, "choose")
        .into_iter()
        .filter(|entry| entry.scheme == "scip")
        .collect();
    // The real dual-config fixture resolves two distinct SCIP `choose`
    // overload identities with the same name.
    assert_eq!(scip_choose.len(), 2);
    assert_ne!(scip_choose[0].symbol_id, scip_choose[1].symbol_id);
    traverse_all(
        &searcher_b,
        &gen_b,
        &all_b,
        "choose",
        Some(1),
        "scip B choose limit1",
    );
    traverse_all(
        &searcher_b,
        &gen_b,
        &all_b,
        "choose",
        Some(7),
        "scip B choose limit7",
    );
    let b_first = searcher_b
        .symbol_name_prefix_page(&gen_b, "choose", SymbolPrefixPageRequest::first_page(1))
        .unwrap();
    assert_eq!(b_first.outcome, SymbolPrefixPageOutcome::Truncated);
    let b_token = b_first.next_cursor.clone().unwrap();
    let b_second = searcher_b
        .symbol_name_prefix_page(
            &gen_b,
            "choose",
            SymbolPrefixPageRequest::with_cursor(1, b_token.clone()),
        )
        .unwrap();
    assert_eq!(
        b_second,
        searcher_b
            .symbol_name_prefix_page(
                &gen_b,
                "choose",
                SymbolPrefixPageRequest::with_cursor(1, b_token.clone()),
            )
            .unwrap()
    );
    assert_ne!(b_first.entries[0].symbol_id, b_second.entries[0].symbol_id);

    // Incremental B publication leaves A fixed and binds old tokens/pins
    // fail-closed.
    traverse_all(
        &searcher_a,
        &gen_a,
        &all_a,
        "choose",
        Some(1),
        "scip A after B choose limit1",
    );
    assert_eq!(
        searcher_a
            .symbol_name_prefix_page(
                &gen_a,
                "choose",
                SymbolPrefixPageRequest::with_cursor(1, b_token.clone()),
            )
            .unwrap_err(),
        SymbolPrefixPageError::CursorSnapshotMismatch {
            requested: gen_b.clone(),
            loaded: gen_a.clone(),
        }
    );
    assert_eq!(
        searcher_b
            .symbol_name_prefix_page(
                &gen_b,
                "choose",
                SymbolPrefixPageRequest::with_cursor(
                    1,
                    forge_cursor(&gen_a, "choose", 1, "choose"),
                ),
            )
            .unwrap_err(),
        SymbolPrefixPageError::CursorSnapshotMismatch {
            requested: gen_a.clone(),
            loaded: gen_b.clone(),
        }
    );
    assert!(matches!(
        searcher_b.symbol_name_prefix_page(&gen_a, "choose", SymbolPrefixPageRequest::default(),),
        Err(SymbolPrefixPageError::SnapshotMismatch { .. })
    ));
    // Wrong prefix and wrong snapshot pins on real SCIP snapshots.
    assert_eq!(
        searcher_b
            .symbol_name_prefix_page(
                &gen_b,
                "other",
                SymbolPrefixPageRequest::with_cursor(1, b_token.clone()),
            )
            .unwrap_err(),
        SymbolPrefixPageError::CursorPrefixMismatch
    );
    assert!(matches!(
        searcher_b.symbol_name_prefix_page(
            "not-the-scip-snapshot",
            "choose",
            SymbolPrefixPageRequest::first_page(1),
        ),
        Err(SymbolPrefixPageError::SnapshotMismatch { .. })
    ));
}

struct SyntheticFixture {
    searcher: Searcher,
    pin: String,
    all: Vec<SymbolPrefixEntry>,
    _root: tempfile::TempDir,
    _idx: tempfile::TempDir,
}

fn build_synthetic_fixture(count: usize) -> SyntheticFixture {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    fs::write(root.path().join("seed.c"), "int seed(void) { return 0; }\n").unwrap();
    let pin = build_minimal_index(root.path(), idx.path());
    let db = idx
        .path()
        .join("generations")
        .join(&pin)
        .join("index.sqlite");
    {
        let store = Store::open_rw(&db).unwrap();
        let max_seed_id: i64 = store
            .conn()
            .query_row("SELECT COALESCE(MAX(id), 0) FROM symbols", [], |row| {
                row.get(0)
            })
            .unwrap();
        let noise_count = count / 10;
        let mut next_id = max_seed_id + 1;
        store.conn().execute_batch("BEGIN").unwrap();
        {
            let mut stmt = store
                .conn()
                .prepare(
                    "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                     VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', NULL, 'l1', 'exact')",
                )
                .unwrap();
            for index in 0..noise_count {
                stmt.execute(params![
                    next_id,
                    format!("noise_key_{index:06}"),
                    format!("aaa_{index:06}")
                ])
                .unwrap();
                next_id += 1;
            }
            for index in 0..count {
                stmt.execute(params![next_id, format!("dup_key_{index:06}"), "dup"])
                    .unwrap();
                next_id += 1;
            }
            for (name, rows) in [
                ("dupa", 30usize),
                ("dupa_2", 5usize),
                ("dupb", 30usize),
                ("dupz", 10usize),
                ("du", 3usize),
                ("duo", 3usize),
                ("duq", 3usize),
                ("zz_sparse_0", 1usize),
                ("zz_sparse_1", 1usize),
                ("zz_sparse_2", 1usize),
            ] {
                for row in 0..rows {
                    stmt.execute(params![next_id, format!("extra_key_{name}_{row:03}"), name])
                        .unwrap();
                    next_id += 1;
                }
            }
        }
        store.conn().execute_batch("COMMIT").unwrap();
    }
    let searcher = Searcher::open_generation(Path::new(""), idx.path(), &pin).unwrap();
    let all = all_symbol_entries(searcher.store());
    SyntheticFixture {
        searcher,
        pin,
        all,
        _root: root,
        _idx: idx,
    }
}

#[test]
fn synthetic_same_name_10k_100k_deep_pages_show_bounded_index_seek_vm_steps_and_rows() {
    let mut first_page_steps = Vec::new(); // (count, steps)
    let mut zz_steps = Vec::new(); // (count, steps)
    let mut offset_steps = Vec::new(); // (count, offset, steps, key_steps, same_steps, range_steps)
    let mut limit_compare = Vec::new(); // (count, limit, shallow_steps, deep_steps)

    for count in [10_000usize, 100_000usize] {
        let fixture = build_synthetic_fixture(count);
        let searcher = &fixture.searcher;
        let pin = &fixture.pin;
        let oracle_dup = oracle_matching(&fixture.all, "dup");
        assert_eq!(oracle_dup.len(), count + 30 + 5 + 30 + 10);
        assert_eq!(
            oracle_dup[..count]
                .iter()
                .filter(|entry| entry.name == "dup")
                .count(),
            count
        );
        assert!(oracle_dup[count..].iter().all(|entry| entry.name != "dup"));

        // First page jumps directly to the prefix lower bound via the existing
        // idx_symbols_name range seek even with leading unrelated names.
        let first = searcher
            .symbol_name_prefix_page(pin, "dup", SymbolPrefixPageRequest::first_page(7))
            .unwrap();
        assert_eq!(first.entries, oracle_dup[..7]);
        assert_eq!(first.outcome, SymbolPrefixPageOutcome::Truncated);
        assert_page_work_invariants(&first, 7, false, 7, true, "synthetic first page");
        assert_eq!(first.work.range_seek_probes, 1);
        assert_eq!(first.work.candidate_rows_accessed, 8);
        assert!(first.work.sqlite_vm_steps < 2_000);
        first_page_steps.push((count, first.work.sqlite_vm_steps));
        let collected = traverse_all(
            searcher,
            pin,
            &fixture.all,
            "dup",
            Some(100),
            &format!("synthetic full traversal count={count} limit=100"),
        );
        assert_eq!(collected.len(), oracle_dup.len());

        let offsets: Vec<usize> = if count == 100_000 {
            vec![1, 10, 100, 10_000, 90_000]
        } else {
            vec![1, 10, 100, 5_000]
        };
        for offset in offsets {
            let key = &oracle_dup[offset - 1];
            assert_eq!(key.name, "dup");
            let token = forge_cursor(pin, "dup", key.symbol_id, &key.name);
            assert!(token.len() <= MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES);
            let page = searcher
                .symbol_name_prefix_page(pin, "dup", SymbolPrefixPageRequest::with_cursor(7, token))
                .unwrap();
            assert_eq!(
                page.entries,
                oracle_dup[offset..offset + 7],
                "deep page offset={offset} count={count}"
            );
            assert_eq!(page.entries[0].symbol_id, oracle_dup[offset].symbol_id);
            assert_eq!(page.outcome, SymbolPrefixPageOutcome::Truncated);
            assert!(page.next_cursor.is_some());
            assert_page_work_invariants(
                &page,
                7,
                true,
                7,
                true,
                &format!("synthetic deep offset={offset} count={count}"),
            );
            assert_eq!(page.work.candidate_rows_accessed, 8);
            assert_eq!(page.work.same_name_rows_accessed, 8);
            assert_eq!(page.work.range_rows_accessed, 0);
            assert_eq!(page.work.range_seek_probes, 0);
            assert_eq!(page.work.same_name_seek_probes, 1);
            assert_eq!(page.work.cursor_key_lookup_probes, 1);
            assert!(page.work.sqlite_vm_steps < 2_000);
            offset_steps.push((
                count,
                offset,
                page.work.sqlite_vm_steps,
                page.work.cursor_key_lookup_sqlite_vm_steps,
                page.work.same_name_sqlite_vm_steps,
                page.work.range_sqlite_vm_steps,
            ));
        }

        // Deep vs shallow at fixed page sizes 1/7/100: same small page work
        // does not grow with the consumed same-name prefix.
        let deep_offset = if count == 100_000 { 90_000 } else { 5_000 };
        for limit in [1usize, 7, 100] {
            let shallow_key = &oracle_dup[0];
            let deep_key = &oracle_dup[deep_offset - 1];
            let shallow_page = searcher
                .symbol_name_prefix_page(
                    pin,
                    "dup",
                    SymbolPrefixPageRequest::with_cursor(
                        limit,
                        forge_cursor(pin, "dup", shallow_key.symbol_id, &shallow_key.name),
                    ),
                )
                .unwrap();
            let deep_page = searcher
                .symbol_name_prefix_page(
                    pin,
                    "dup",
                    SymbolPrefixPageRequest::with_cursor(
                        limit,
                        forge_cursor(pin, "dup", deep_key.symbol_id, &deep_key.name),
                    ),
                )
                .unwrap();
            assert_eq!(
                shallow_page.entries,
                oracle_dup[1..1 + limit],
                "shallow limit={limit} count={count}"
            );
            assert_eq!(
                deep_page.entries,
                oracle_dup[deep_offset..deep_offset + limit],
                "deep limit={limit} count={count}"
            );
            assert_eq!(deep_page.outcome, SymbolPrefixPageOutcome::Truncated);
            assert_page_work_invariants(
                &deep_page,
                limit,
                true,
                limit,
                true,
                &format!("synthetic deep limit={limit} count={count}"),
            );
            assert_eq!(deep_page.work.candidate_rows_accessed, limit + 1);
            assert_eq!(deep_page.work.same_name_rows_accessed, limit + 1);
            assert_eq!(deep_page.work.range_rows_accessed, 0);
            assert!(
                deep_page.work.sqlite_vm_steps <= shallow_page.work.sqlite_vm_steps + 100,
                "count={count} limit={limit} shallow={} deep={}",
                shallow_page.work.sqlite_vm_steps,
                deep_page.work.sqlite_vm_steps
            );
            assert!(
                deep_page.work.sqlite_vm_steps < 10_000,
                "count={count} limit={limit} deep_steps={}",
                deep_page.work.sqlite_vm_steps
            );
            limit_compare.push((
                count,
                limit,
                shallow_page.work.sqlite_vm_steps,
                deep_page.work.sqlite_vm_steps,
            ));
        }

        // Near and at the same-name bucket end: the second range segment
        // continues strictly after the last same-name id with a combined hard
        // cap of limit+1 candidate rows and both segments reported separately.
        for offset in [count - 3, count] {
            let key = &oracle_dup[offset - 1];
            assert_eq!(key.name, "dup");
            let page = searcher
                .symbol_name_prefix_page(
                    pin,
                    "dup",
                    SymbolPrefixPageRequest::with_cursor(
                        7,
                        forge_cursor(pin, "dup", key.symbol_id, &key.name),
                    ),
                )
                .unwrap();
            assert_eq!(page.entries, oracle_dup[offset..offset + 7]);
            assert_eq!(page.outcome, SymbolPrefixPageOutcome::Truncated);
            assert_page_work_invariants(
                &page,
                7,
                true,
                7,
                true,
                &format!("synthetic bucket-end offset={offset} count={count}"),
            );
            let expected_same = count - offset;
            assert_eq!(page.work.same_name_rows_accessed, expected_same);
            assert_eq!(page.work.range_rows_accessed, 8 - expected_same);
            assert_eq!(page.work.candidate_rows_accessed, 8);
            assert_eq!(page.work.same_name_seek_probes, 1);
            assert_eq!(page.work.range_seek_probes, 1);
            assert!(page.work.same_name_sqlite_vm_steps > 0);
            assert!(page.work.range_sqlite_vm_steps > 0);
            assert!(page.work.sqlite_vm_steps < 2_000);
            eprintln!(
                "[symbol-prefix-page] count={count} bucket_end_offset={offset} limit=7 steps={} candidate_rows=8 key_lookup_steps={} same_name_steps={} same_name_rows={} range_steps={} range_rows={}",
                page.work.sqlite_vm_steps,
                page.work.cursor_key_lookup_sqlite_vm_steps,
                page.work.same_name_sqlite_vm_steps,
                page.work.same_name_rows_accessed,
                page.work.range_sqlite_vm_steps,
                page.work.range_rows_accessed,
            );
        }

        // Sparse prefix far after the large buckets still performs one bounded
        // range seek, returns only its 3 matches, and proves exhaustion.
        let oracle_zz = oracle_matching(&fixture.all, "zz_");
        assert_eq!(oracle_zz.len(), 3);
        let zz = searcher
            .symbol_name_prefix_page(pin, "zz_", SymbolPrefixPageRequest::first_page(7))
            .unwrap();
        assert_eq!(zz.entries, oracle_zz);
        assert_eq!(zz.outcome, SymbolPrefixPageOutcome::Exhausted);
        assert!(zz.next_cursor.is_none());
        assert_page_work_invariants(&zz, 7, false, 3, false, "synthetic sparse prefix");
        assert_eq!(zz.work.candidate_rows_accessed, 3);
        assert_eq!(zz.work.range_seek_probes, 1);
        assert!(zz.work.sqlite_vm_steps < 2_000);
        zz_steps.push((count, zz.work.sqlite_vm_steps));
        let zz_all = traverse_all(
            searcher,
            pin,
            &fixture.all,
            "zz_",
            Some(1),
            &format!("synthetic sparse traversal count={count} limit=1"),
        );
        assert_eq!(zz_all, oracle_zz);

        let no_hit = searcher
            .symbol_name_prefix_page(pin, "qqq_no_such", SymbolPrefixPageRequest::default())
            .unwrap();
        assert!(no_hit.entries.is_empty());
        assert_eq!(no_hit.outcome, SymbolPrefixPageOutcome::Exhausted);
        assert!(no_hit.next_cursor.is_none());
        assert_page_work_invariants(&no_hit, 20, false, 0, false, "synthetic no-hit");
        assert_eq!(no_hit.work.candidate_rows_accessed, 0);
        assert_eq!(no_hit.work.range_seek_probes, 1);
        assert!(no_hit.work.sqlite_vm_steps < 2_000);
    }

    // Scale comparison 10k -> 100k: unrelated-name range seek and same-name
    // deep seek stay bounded (no linear scan of already-consumed identities).
    let small_first = first_page_steps
        .iter()
        .find(|(count, _)| *count == 10_000)
        .unwrap()
        .1;
    let large_first = first_page_steps
        .iter()
        .find(|(count, _)| *count == 100_000)
        .unwrap()
        .1;
    assert!(
        large_first <= small_first + 100,
        "first page steps 10k={small_first} 100k={large_first}"
    );
    let small_zz = zz_steps
        .iter()
        .find(|(count, _)| *count == 10_000)
        .unwrap()
        .1;
    let large_zz = zz_steps
        .iter()
        .find(|(count, _)| *count == 100_000)
        .unwrap()
        .1;
    assert!(
        large_zz <= small_zz + 100,
        "sparse range steps 10k={small_zz} 100k={large_zz}"
    );

    for count in [10_000usize, 100_000usize] {
        let values: Vec<(usize, usize, usize, usize, usize)> = offset_steps
            .iter()
            .filter(|(row_count, _, _, _, _, _)| *row_count == count)
            .map(|(_, offset, steps, key_steps, same_steps, range_steps)| {
                (*offset, *steps, *key_steps, *same_steps, *range_steps)
            })
            .collect();
        let (_, shallow, shallow_key, shallow_same, shallow_range) = *values
            .iter()
            .find(|(offset, _, _, _, _)| *offset == 1)
            .unwrap();
        assert_eq!(shallow_range, 0);
        for (offset, steps, key_steps, same_steps, range_steps) in &values {
            assert_eq!(*range_steps, 0);
            assert!(
                *steps <= shallow + 100,
                "count={count} offset={offset} steps={steps} shallow={shallow}"
            );
            assert!(
                *key_steps <= shallow_key + 100,
                "count={count} offset={offset} key_lookup_steps={key_steps} shallow={shallow_key}"
            );
            assert!(
                *same_steps <= shallow_same + 100,
                "count={count} offset={offset} same_name_steps={same_steps} shallow={shallow_same}"
            );
            eprintln!(
                "[symbol-prefix-page] count={count} offset={offset} limit=7 steps={steps} candidate_rows=8 key_lookup_steps={key_steps} same_name_steps={same_steps} same_name_rows=8 range_steps={range_steps} range_rows=0"
            );
        }
        eprintln!(
            "[symbol-prefix-page] count={count} first_page_steps={} sparse_prefix_steps={}",
            first_page_steps
                .iter()
                .find(|(row_count, _)| *row_count == count)
                .unwrap()
                .1,
            zz_steps
                .iter()
                .find(|(row_count, _)| *row_count == count)
                .unwrap()
                .1
        );
    }
    for (count, limit, shallow, deep) in limit_compare {
        eprintln!(
            "[symbol-prefix-page] count={count} limit={limit} shallow_steps={shallow} deep_steps={deep} candidate_rows={}",
            limit + 1
        );
    }
}
