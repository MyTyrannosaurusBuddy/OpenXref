//! Programmatic `serve()` configuration/loopback contract for #285 CLI/server
//! mount-blame root wiring (failure paths only; successful TCP serving is
//! covered by real `xref serve` subprocess tests in xref-cli).

use std::path::PathBuf;

use xref_index::history::AuthorizedMountRoot;
use xref_server::ServerOptions;

fn abs_root(suffix: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(format!(r"C:\openxref mount blame serve {suffix}\a=b"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(format!("/tmp/openxref mount blame serve {suffix}/a=b"))
    }
}

fn base_options(index: PathBuf, bind: &str) -> ServerOptions {
    ServerOptions {
        root: None,
        index_dir: index,
        static_dir: None,
        port: 0,
        bind: bind.to_string(),
        workers: 1,
        snapshot: None,
        file_diff_old_snapshot: None,
        file_history_pages: false,
        directory_history_pages: false,
        symbol_name_substring: false,
        symbol_name_qualified: false,
        tree_descendants: false,
        h2c_search_cancel: false,
        mount_history_roots: Vec::new(),
        mount_blame_roots: Vec::new(),
        mount_diff_old_snapshot: None,
        mount_diff_roots: Vec::new(),
        cors_origins: Vec::new(),
    }
}

#[test]
fn programmatic_serve_mount_blame_roots_validate_and_require_loopback_before_index() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_index = tmp.path().join("missing-index");
    let root = abs_root("valid");
    let valid = vec![AuthorizedMountRoot {
        mount: "mount-one".to_string(),
        repo_root: root.clone(),
    }];
    assert!(xref_server::validate_mount_blame_roots(&[]).is_ok());
    assert!(xref_server::validate_mount_blame_roots(&valid).is_ok());

    // Non-loopback / wildcard binds are rejected before opening any index
    // pool, with the correct mount-blame flag diagnostic.
    for bind in ["0.0.0.0", "::", "203.0.113.10"] {
        let mut opts = base_options(missing_index.clone(), bind);
        opts.mount_blame_roots = valid.clone();
        let error = xref_server::serve(&opts).unwrap_err().to_string();
        assert!(
            error.contains("--mount-blame-root") && error.contains("loopback"),
            "bind {bind}: {error}"
        );
        assert!(!error.contains("mount-history"), "bind {bind}: {error}");
        assert!(
            !error.contains("is the index built"),
            "bind {bind}: {error}"
        );
    }

    // Invalid programmatic mapping is rejected before index loading (same
    // structural rules as #261/#266, blame-specific diagnostics).
    for (roots, needle) in [
        (
            vec![AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: PathBuf::from("relative/root"),
            }],
            "absolute",
        ),
        (
            vec![
                AuthorizedMountRoot {
                    mount: "mount-one".to_string(),
                    repo_root: root.clone(),
                },
                AuthorizedMountRoot {
                    mount: "mount-one".to_string(),
                    repo_root: root.clone(),
                },
            ],
            "duplicate",
        ),
        (
            vec![AuthorizedMountRoot {
                mount: "mount/../one".to_string(),
                repo_root: root.clone(),
            }],
            "mount key",
        ),
    ] {
        let mut opts = base_options(missing_index.clone(), "127.0.0.1");
        opts.mount_blame_roots = roots;
        let error = xref_server::serve(&opts).unwrap_err().to_string();
        assert!(
            error.contains("--mount-blame-root")
                && error.contains("configuration")
                && error.contains(needle),
            "{needle}: {error}"
        );
        assert!(!error.contains("mount-history"), "{error}");
        assert!(!error.contains("is the index built"), "{error}");
    }

    // Valid loopback mapping passes validation and reaches index loading.
    let mut valid_opts = base_options(missing_index.clone(), "127.0.0.1");
    valid_opts.mount_blame_roots = valid.clone();
    let error = xref_server::serve(&valid_opts).unwrap_err().to_string();
    assert!(error.contains("is the index built"), "{error}");

    // History-only loopback gate and blame-specific diagnostics remain
    // independent; blame-only never triggers the history flag message.
    let mut history_opts = base_options(missing_index.clone(), "0.0.0.0");
    history_opts.mount_history_roots = valid.clone();
    let error = xref_server::serve(&history_opts).unwrap_err().to_string();
    assert!(
        error.contains("--mount-history-root") && error.contains("loopback"),
        "{error}"
    );
    assert!(!error.contains("--mount-blame-root"), "{error}");

    // Default no-opt-in bind behavior is unchanged: no loopback rejection.
    let default_opts = base_options(missing_index, "0.0.0.0");
    let error = xref_server::serve(&default_opts).unwrap_err().to_string();
    assert!(error.contains("is the index built"), "{error}");
    assert!(!error.contains("loopback"), "{error}");
}
