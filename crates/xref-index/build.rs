use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-env-changed=OPENXREF_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=OPENXREF_BUILD_DIRTY");

    let commit = std::env::var("OPENXREF_BUILD_COMMIT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| git(&["rev-parse", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_string());
    let dirty = std::env::var("OPENXREF_BUILD_DIRTY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            git(&["status", "--porcelain", "--untracked-files=no"])
                .map(|s| if s.is_empty() { "false" } else { "true" }.to_string())
        })
        .unwrap_or_else(|| "unknown".to_string());

    println!("cargo:rustc-env=OPENXREF_GIT_COMMIT={commit}");
    println!("cargo:rustc-env=OPENXREF_GIT_DIRTY={dirty}");

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let short = if commit == "unknown" {
        "unknown".to_string()
    } else {
        commit.chars().take(12).collect()
    };
    let suffix = if dirty == "true" { ".dirty" } else { "" };
    println!("cargo:rustc-env=OPENXREF_BUILD_VERSION={version}+{short}{suffix}");
    println!("cargo:rustc-env=OPENXREF_BUILD_DETAIL={version} commit {commit} dirty {dirty}");
}
