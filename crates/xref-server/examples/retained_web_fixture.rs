//! Test-only local TCP fixture that mounts the opt-in #252 retained HTTP
//! library router (the 30-route set including `/api/v1/workspace`,
//! `/api/v1/file`, `/api/v1/file/history[/pages]`, `/api/v1/tree`, etc.) over
//! an explicit `RetainedService`. It does not change the default `serve()`
//! router, CLI, Web production behavior, index/schema or deployment paths.
//!
//! Usage:
//!   cargo run --release -p xref-server --example retained_web_fixture -- \
//!     --index <index-dir> --root <repo-root> --default <generation> \
//!     [--pin <generation> ...] [--bind 127.0.0.1] [--port 0]
//!
//! The resolved listen address is printed as `retained_web_fixture listening
//! on <addr>` once the Router is serving.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use xref_index::RetainedPoolRegistryOptions;
use xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router;
use xref_server::{FileHistoryPagesOptions, RetainedService, RetainedServiceOptions};

struct Args {
    index: PathBuf,
    root: PathBuf,
    default_generation: String,
    pinned: Vec<String>,
    bind: String,
    port: u16,
}

fn parse_args() -> Result<Args, String> {
    let mut index: Option<PathBuf> = None;
    let mut root: Option<PathBuf> = None;
    let mut default_generation: Option<String> = None;
    let mut pinned = Vec::new();
    let mut bind = "127.0.0.1".to_string();
    let mut port: u16 = 0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let next = args
            .next()
            .ok_or_else(|| format!("missing value for {arg}"))?;
        match arg.as_str() {
            "--index" => index = Some(PathBuf::from(next)),
            "--root" => root = Some(PathBuf::from(next)),
            "--default" => default_generation = Some(next),
            "--pin" => pinned.push(next),
            "--bind" => bind = next,
            "--port" => {
                port = next
                    .parse::<u16>()
                    .map_err(|error| format!("invalid --port {next:?}: {error}"))?;
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Args {
        index: index.ok_or_else(|| "--index is required".to_string())?,
        root: root.ok_or_else(|| "--root is required".to_string())?,
        default_generation: default_generation
            .ok_or_else(|| "--default is required".to_string())?,
        pinned,
        bind,
        port,
    })
}

fn fixture_options(resident_generations: usize) -> RetainedServiceOptions {
    let max_resident_generations = resident_generations.clamp(1, 4);
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations,
            workers_per_generation: 1,
        },
        workers: 4,
        max_queued_requests: 32,
        queue_timeout: std::time::Duration::from_secs(5),
        history: FileHistoryPagesOptions::default(),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args().map_err(|message| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{message}\nusage: retained_web_fixture --index <dir> --root <dir> --default <generation> [--pin <generation> ...] [--bind <addr>] [--port <n>]"),
        )
    })?;
    if args
        .pinned
        .iter()
        .any(|pin| pin == &args.default_generation)
    {
        return Err("default generation must not also be passed via --pin".into());
    }
    let resident_generations = 1 + args.pinned.len();
    let service = RetainedService::new(
        &args.index,
        &args.root,
        fixture_options(resident_generations),
    )?;
    drop(service.initialize_default(&args.default_generation)?);
    for pin in &args.pinned {
        drop(service.pin_generation(pin)?);
    }
    let old_generation = args
        .pinned
        .first()
        .cloned()
        .unwrap_or_else(|| args.default_generation.clone());
    let router = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router(
        Arc::clone(&service),
        &old_generation,
        &args.default_generation,
    )?;
    let listener = tokio::net::TcpListener::bind((args.bind.as_str(), args.port)).await?;
    let address: SocketAddr = listener.local_addr()?;
    println!("retained_web_fixture listening on {address}");
    axum::serve(listener, router).await?;
    Ok(())
}
