//! Programmatic `serve()` configuration/loopback contract for #294 CLI/server
//! mount-diff flags (failure paths only; successful TCP serving is covered by
//! real `xref serve` subprocess tests in xref-cli).

use std::path::PathBuf;

use xref_index::history::AuthorizedMountRoot;
use xref_server::ServerOptions;

fn abs_root(suffix: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(format!(r"C:\openxref mount diff serve {suffix}\a=b"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(format!("/tmp/openxref mount diff serve {suffix}/a=b"))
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
fn programmatic_serve_mount_diff_roots_validate_and_require_loopback_before_index() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_index = tmp.path().join("missing-index");
    let root = abs_root("valid");
    let valid = vec![AuthorizedMountRoot {
        mount: "mount-one".to_string(),
        repo_root: root.clone(),
    }];
    assert!(xref_server::validate_mount_diff_roots(&[]).is_ok());
    assert!(xref_server::validate_mount_diff_roots(&valid).is_ok());

    // Missing partner flags fail before index loading with explicit flag
    // diagnostics and never silently fall back to CURRENT or other root lists.
    let check = |opts: ServerOptions, needles: &[&str]| {
        let error = xref_server::serve(&opts).unwrap_err().to_string();
        for needle in needles {
            assert!(error.contains(needle), "{needle}: {error}");
        }
        assert!(!error.contains("is the index built"), "{error}");
    };
    let mut opts = base_options(missing_index.clone(), "127.0.0.1");
    opts.mount_diff_roots = valid.clone();
    opts.snapshot = Some("gen-new".to_string());
    check(opts, &["--mount-diff-old-snapshot"]);
    let mut opts = base_options(missing_index.clone(), "127.0.0.1");
    opts.mount_diff_old_snapshot = Some("gen-old".to_string());
    opts.snapshot = Some("gen-new".to_string());
    check(opts, &["--mount-diff-root"]);
    let mut opts = base_options(missing_index.clone(), "127.0.0.1");
    opts.mount_diff_roots = valid.clone();
    opts.mount_diff_old_snapshot = Some("gen-old".to_string());
    check(opts, &["--snapshot", "CURRENT"]);
    let mut opts = base_options(missing_index.clone(), "127.0.0.1");
    opts.mount_diff_roots = valid.clone();
    opts.mount_diff_old_snapshot = Some(String::new());
    opts.snapshot = Some("gen-new".to_string());
    check(opts, &["--mount-diff-old-snapshot"]);
    let mut opts = base_options(missing_index.clone(), "127.0.0.1");
    opts.mount_diff_roots = valid.clone();
    opts.mount_diff_old_snapshot = Some("gen-old".to_string());
    opts.snapshot = Some("   ".to_string());
    check(opts, &["--snapshot", "CURRENT"]);
    let mut opts = base_options(missing_index.clone(), "127.0.0.1");
    opts.mount_diff_roots = valid.clone();
    opts.mount_diff_old_snapshot = Some("gen-old".to_string());
    opts.snapshot = Some("CURRENT".to_string());
    check(opts, &["--snapshot", "reserved CURRENT"]);
    let mut opts = base_options(missing_index.clone(), "127.0.0.1");
    opts.mount_diff_roots = valid.clone();
    opts.mount_diff_old_snapshot = Some(" CURRENT ".to_string());
    opts.snapshot = Some("gen-new".to_string());
    check(opts, &["--mount-diff-old-snapshot", "reserved CURRENT"]);

    // Single-repo fixed file-diff combination is unsupported and rejected
    // before index loading/bind (diagnostic names both diff flags).
    let mut combo = base_options(missing_index.clone(), "127.0.0.1");
    combo.mount_diff_roots = valid.clone();
    combo.mount_diff_old_snapshot = Some("gen-old".to_string());
    combo.snapshot = Some("gen-new".to_string());
    combo.file_diff_old_snapshot = Some("gen-old".to_string());
    combo.root = Some(abs_root("single-root"));
    let error = xref_server::serve(&combo).unwrap_err().to_string();
    assert!(
        error.contains("--file-diff-old-snapshot") && error.contains("--mount-diff"),
        "{error}"
    );
    assert!(!error.contains("is the index built"), "{error}");

    // Invalid programmatic mapping is rejected before index loading (same
    // structural rules as #261/#266/#285, mount-diff-specific diagnostics).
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
        opts.mount_diff_old_snapshot = Some("gen-old".to_string());
        opts.snapshot = Some("gen-new".to_string());
        opts.mount_diff_roots = roots;
        let error = xref_server::serve(&opts).unwrap_err().to_string();
        assert!(
            error.contains("--mount-diff-root")
                && error.contains("configuration")
                && error.contains(needle),
            "{needle}: {error}"
        );
        assert!(!error.contains("mount-history"), "{error}");
        assert!(!error.contains("mount-blame"), "{error}");
        assert!(!error.contains("is the index built"), "{error}");
    }

    // Non-loopback / wildcard binds are rejected before opening any index
    // pool, with the correct mount-diff flag diagnostic.
    for bind in ["0.0.0.0", "::", "203.0.113.10"] {
        let mut opts = base_options(missing_index.clone(), bind);
        opts.mount_diff_old_snapshot = Some("gen-old".to_string());
        opts.snapshot = Some("gen-new".to_string());
        opts.mount_diff_roots = valid.clone();
        let error = xref_server::serve(&opts).unwrap_err().to_string();
        assert!(
            error.contains("--mount-diff-root") && error.contains("loopback"),
            "bind {bind}: {error}"
        );
        assert!(!error.contains("mount-history"), "bind {bind}: {error}");
        assert!(!error.contains("mount-blame"), "bind {bind}: {error}");
        assert!(
            !error.contains("is the index built"),
            "bind {bind}: {error}"
        );
    }

    // Valid loopback flags pass validation and attempt the explicit serving
    // generation open (missing index fails there, before bind/Git).
    let mut valid_opts = base_options(missing_index.clone(), "127.0.0.1");
    valid_opts.mount_diff_old_snapshot = Some("gen-old".to_string());
    valid_opts.snapshot = Some("gen-new".to_string());
    valid_opts.mount_diff_roots = valid;
    let error = xref_server::serve(&valid_opts).unwrap_err().to_string();
    assert!(error.contains("gen-new"), "{error}");
    assert!(error.contains("required reader lease"), "{error}");
    assert!(!error.contains("--mount-diff-root"), "{error}");
}
