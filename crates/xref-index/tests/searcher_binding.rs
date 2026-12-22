//! Searcher/store binding tests across CWD changes (#104 P1 follow-up).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    load_generation, Searcher, SearcherBindingError, SymbolLocationQueryError,
};
use xref_index::store::Store;

struct CwdGuard {
    original: PathBuf,
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = env::set_current_dir(&self.original);
    }
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn force_generation_name(index: &Path, old_gen: &str, new_gen: &str) {
    if old_gen == new_gen {
        return;
    }
    let generations = index.join("generations");
    fs::rename(generations.join(old_gen), generations.join(new_gen)).unwrap();
    let manifest_path = generations.join(new_gen).join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["generation"] = Value::String(new_gen.to_string());
    if let Some(segments) = manifest["segments"].as_array_mut() {
        for segment in segments {
            if segment.get("generation").is_some() {
                segment["generation"] = Value::String(new_gen.to_string());
            }
        }
    }
    if let Some(packs) = manifest["content"]["packs"].as_array_mut() {
        for pack in packs {
            if pack.get("generation").is_some() {
                pack["generation"] = Value::String(new_gen.to_string());
            }
        }
    }
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let db = generations.join(new_gen).join("index.sqlite");
    {
        let rw = Store::open_rw(&db).unwrap();
        rw.set_meta("generation", new_gen).unwrap();
        rw.conn()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
    }
    fs::write(index.join("CURRENT"), new_gen).unwrap();
}

#[test]
fn store_open_locks_canonical_database_path_before_cwd_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let base_a = tmp.path().join("a");
    let base_b = tmp.path().join("b");
    let source_a = base_a.join("src");
    let source_b = base_b.join("src");
    let index_a = base_a.join("idx");
    let index_b = base_b.join("idx");
    let anchor = "int anchor_fn(void) { return 0; }\n";
    write(&source_a, "anchor.c", anchor);
    write(&source_b, "anchor.c", anchor);
    build_index(&IndexOptions::new(&source_a, &index_a)).unwrap();
    let gen_a = fs::read_to_string(index_a.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    build_index(&IndexOptions::new(&source_b, &index_b)).unwrap();
    let gen_b = fs::read_to_string(index_b.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    // Two separate index directories can independently allocate the same
    // generation name; reproduce the same relative database path under both.
    force_generation_name(&index_b, &gen_b, &gen_a);
    let relative_db = Path::new("idx")
        .join("generations")
        .join(&gen_a)
        .join("index.sqlite");
    let expected_b = fs::canonicalize(base_b.join(&relative_db)).unwrap();
    let expected_a = fs::canonicalize(base_a.join(&relative_db)).unwrap();
    let b_only_id = {
        let mut store = Store::open_rw(&expected_b).unwrap();
        let file_id: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='anchor.c'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let symbol_id = store
            .upsert_symbol(
                "l1",
                "b_only_key",
                None,
                "c",
                "b_only_symbol",
                "function",
                None,
                None,
                None,
                None,
                false,
                "l1",
            )
            .unwrap();
        store
            .insert_symbol_location(symbol_id, file_id, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        symbol_id
    };

    let original_cwd = env::current_dir().unwrap();
    let _guard = CwdGuard {
        original: original_cwd,
    };
    env::set_current_dir(&base_b).unwrap();

    // Relative open captures the canonical absolute B database path at open
    // time for read-only, read-write and newly-created stores.
    let store_b = Store::open(&relative_db).unwrap();
    assert_eq!(store_b.database_path(), expected_b);
    assert!(store_b.database_path().is_absolute());
    let rw_b = Store::open_rw(&relative_db).unwrap();
    assert_eq!(rw_b.database_path(), expected_b);
    drop(rw_b);
    let created = Store::create(Path::new("relative-create.sqlite")).unwrap();
    assert_eq!(
        created.database_path(),
        fs::canonicalize(base_b.join("relative-create.sqlite")).unwrap()
    );
    drop(created);

    // Switch to A's directory, where the same relative path names A's
    // database file; the already-open B connection must still be bound to B.
    env::set_current_dir(&base_a).unwrap();
    assert_eq!(store_b.database_path(), expected_b);
    let snapshot_a = load_generation(Path::new("idx"), &gen_a).unwrap();
    match Searcher::from_snapshot(snapshot_a, store_b) {
        Err(SearcherBindingError::StorePathMismatch {
            snapshot_path,
            store_path,
        }) => {
            assert_eq!(snapshot_path, expected_a.display().to_string());
            assert_eq!(store_path, expected_b.display().to_string());
            assert_ne!(snapshot_path, store_path);
        }
        Ok(_) => panic!("relative B store opened before CWD switch must be rejected"),
        Err(other) => panic!("unexpected cross-CWD binding error: {other:?}"),
    }

    // Same-generation independent read connection from the now-current A
    // directory remains a positive control and must not see B-only identity.
    let store_a = Store::open(&relative_db).unwrap();
    assert_eq!(store_a.database_path(), expected_a);
    let snapshot_a2 = load_generation(Path::new("idx"), &gen_a).unwrap();
    let a = Searcher::from_snapshot(snapshot_a2, store_a).unwrap();
    assert_eq!(a.snapshot_id(), gen_a);
    match a.symbol_location_by_id(&gen_a, b_only_id) {
        Err(SymbolLocationQueryError::UnknownSymbol {
            snapshot_id,
            symbol_id,
        }) => {
            assert_eq!(snapshot_id, gen_a);
            assert_eq!(symbol_id, b_only_id);
        }
        other => panic!("A must not know B-only symbol {b_only_id}: {other:?}"),
    }
}
