//! Heuristic name resolution: link reference sites to symbol definitions.
//!
//! This is the L1 (syntactic) layer. Evidence is scored so that the UI can
//! show a confidence value and callers can prefer precise L2 data later.
//!
//! Evidence (highest first):
//!   100  definition in the same file
//!    50  definition in a file reachable through include/import
//!    20  definition in the same directory
//!    10  the name is globally unique in the index
//!     1  everything else
//!
//! Ties are broken by source distance (nearest definition wins).

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Result;

use crate::store::{Resolution, Store, STATUS_AMBIGUOUS, STATUS_RESOLVED};

#[derive(Debug, Default, Clone)]
pub struct ResolveReport {
    pub refs: usize,
    pub resolved: usize,
    pub unresolved: usize,
    pub ambiguous: usize,
    /// Declaration/definition symbols merged by evidence.
    pub merged: usize,
}

/// Everything the resolver needs per symbol id, stored once.
struct SymbolMeta {
    kind: String,
    container: Option<String>,
    is_local: bool,
    scope: Option<String>,
}

/// Maximum include-graph depth for reachability.
const MAX_INCLUDE_DEPTH: usize = 4;

/// file_id -> name -> [(symbol_id, line)]
type FileNameIndex = HashMap<i64, HashMap<String, Vec<(i64, u32)>>>;

/// file_id -> (scope, name) -> symbol ids
type ScopeIndex = HashMap<i64, HashMap<(Option<String>, String), Vec<i64>>>;

/// Optional stage timing: set XREF_TIMING=1 to print per-stage durations.
macro_rules! mark {
    ($label:expr, $t:expr) => {
        if std::env::var_os("XREF_TIMING").is_some() {
            eprintln!("[timing]   {:>10} {:?}", $label, $t.elapsed());
        }
    };
}

pub fn resolve(store: &mut Store) -> Result<ResolveReport> {
    resolve_with_batch(store, 100_000)
}

/// Resolve with a bounded reference batch size: refs are read page by page
/// (id cursor), so the whole refs table is never resident. Note that
/// symbols_by_name/by_file and the merge indexes are still fully resident;
/// this does not make the resolver globally bounded.
pub fn resolve_with_batch(store: &mut Store, ref_batch: usize) -> Result<ResolveReport> {
    let ref_batch = ref_batch.max(1);
    let includes = store.all_includes()?;
    let paths = store.file_paths()?;

    let mut path_to_id: HashMap<String, i64> = HashMap::new();
    let mut basename_to_ids: HashMap<String, Vec<i64>> = HashMap::new();
    let mut dir_of: HashMap<i64, String> = HashMap::new();
    let mut by_dir: HashMap<String, Vec<i64>> = HashMap::new();
    for (id, p) in &paths {
        let key = p.to_lowercase();
        path_to_id.insert(key.clone(), *id);
        let base = key.rsplit('/').next().unwrap_or(&key).to_string();
        basename_to_ids.entry(base).or_default().push(*id);
        let dir = key
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        by_dir.entry(dir.clone()).or_default().push(*id);
        dir_of.insert(*id, dir);
    }

    // Direct include edges: file -> set of included files.
    let mut include_map: HashMap<i64, HashSet<i64>> = HashMap::new();
    for (file_id, target, quoted) in &includes {
        let from_path = match paths.get(file_id) {
            Some(p) => p,
            None => continue,
        };
        let targets =
            resolve_include_target(target, *quoted, from_path, &path_to_id, &basename_to_ids);
        include_map.entry(*file_id).or_default().extend(targets);
    }

    // Merge declaration/definition pairs that share a file or are connected
    // by include/import edges. Unrelated same-named symbols stay separate.
    let t_merge = std::time::Instant::now();
    let merged = merge_declarations(store, &include_map)?;
    mark!("merge", t_merge);
    // Symbol indexes are rebuilt per name bucket below.

    // (scope/name/kind indexes are built inside each name bucket)

    let mut updates: Vec<Resolution> = Vec::new();
    let mut resolutions_total = 0usize;
    let mut apply_mid = std::time::Duration::ZERO;
    let mut report = ResolveReport {
        refs: 0,
        merged,
        ..Default::default()
    };
    let mut reach_cache: HashMap<i64, HashSet<i64>> = HashMap::new();
    let t_refs = std::time::Instant::now();

    // Resolutions go to a plan table first; the final write is set-based and
    // ordered, so processing order cannot change ref_targets rowids.
    store.create_resolution_plan()?;
    // Composite index for (name, id) cursor reads.
    store.create_refs_name_index()?;
    const NAME_BUCKET: usize = 50_000;
    const SOFT_GROUP: usize = 200_000;
    const HARD_GROUP: usize = 1_000_000;
    let names: Vec<String> = {
        let mut stmt = store.conn().prepare(
            "SELECT DISTINCT name FROM refs WHERE resolution_status='unresolved' ORDER BY name",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    // Oversized name groups are isolated into their own bucket (one SQL pass,
    // not one query per name); a hard limit refuses instead of loading them.
    let oversize: Vec<(String, i64)> = {
        let mut stmt = store.conn().prepare(
            "SELECT s.name, COUNT(*) FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
             GROUP BY s.name HAVING COUNT(*) > ?1",
        )?;
        let rows = stmt.query_map(rusqlite::params![SOFT_GROUP as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if let Some((name, count)) = oversize.iter().find(|(_, c)| *c as usize > HARD_GROUP) {
        anyhow::bail!(
            "unsupported: name {name:?} has {count} symbols, over the {HARD_GROUP} limit"
        );
    }
    let oversize_names: HashSet<&str> = oversize.iter().map(|(n, _)| n.as_str()).collect();
    let mut chunks: Vec<Vec<String>> = names
        .iter()
        .filter(|n| !oversize_names.contains(n.as_str()))
        .cloned()
        .collect::<Vec<_>>()
        .chunks(NAME_BUCKET)
        .map(|c| c.to_vec())
        .collect();
    for (name, _) in &oversize {
        chunks.push(vec![name.clone()]);
    }
    let mut d_index = std::time::Duration::ZERO;
    for name_chunk in &chunks {
        let t_index = std::time::Instant::now();
        // Only this name group is resident; every index below is rebuilt.
        let sym_rows = store.symbols_by_names(name_chunk)?;
        let mut per_name: HashMap<&str, usize> = HashMap::new();
        for c in &sym_rows {
            *per_name.entry(c.name.as_str()).or_default() += 1;
        }
        let max_sym_group = per_name.values().copied().max().unwrap_or(0);
        let mut symbols_by_name: HashMap<String, Vec<crate::store::SymbolRow>> = HashMap::new();
        for c in sym_rows {
            symbols_by_name.entry(c.name.clone()).or_default().push(c);
        }
        let mut sym_by_scope_name: ScopeIndex = HashMap::new();
        let mut by_file: FileNameIndex = HashMap::new();
        let mut meta_of: HashMap<i64, SymbolMeta> = HashMap::new();
        for c in symbols_by_name.values().flatten() {
            sym_by_scope_name
                .entry(c.file_id)
                .or_default()
                .entry((c.scope.clone(), c.name.clone()))
                .or_default()
                .push(c.id);
            meta_of.entry(c.id).or_insert_with(|| SymbolMeta {
                kind: c.kind.clone(),
                container: c.container.clone(),
                is_local: c.is_local,
                scope: c.scope.clone(),
            });
            by_file
                .entry(c.file_id)
                .or_default()
                .entry(c.name.clone())
                .or_default()
                .push((c.id, c.line));
        }
        // Uniqueness inside this name group only, over module-level symbols.
        let unique_names: HashSet<&str> = symbols_by_name
            .iter()
            .filter_map(|(name, v)| {
                let module: Vec<_> = v.iter().filter(|s| s.container.is_none()).collect();
                let mut ids: HashSet<i64> = HashSet::new();
                if !module.is_empty() && module.iter().all(|s| ids.insert(s.id)) && ids.len() == 1 {
                    Some(name.as_str())
                } else {
                    None
                }
            })
            .collect();

        d_index += t_index.elapsed();
        store.fill_name_bucket(name_chunk)?;
        let batch = store.unresolved_refs_in_bucket()?;
        report.refs += batch.len();
        if std::env::var_os("XREF_TIMING").is_some() {
            eprintln!(
                "[timing]   bucket names={} refs={} max_symbol_group={}",
                name_chunk.len(),
                batch.len(),
                max_sym_group
            );
        }

        // Enclosing backfill for this batch; the batch is released at the end
        // of the iteration.
        let t_enc = std::time::Instant::now();
        let mut enclosing_updates: Vec<(i64, i64)> = Vec::new();
        // Per-file scope index, built only for files in this batch.
        let mut file_scope_cache: HashMap<i64, HashMap<String, Vec<i64>>> = HashMap::new();
        for r in &batch {
            let Some(enc) = &r.enclosing_key else {
                continue;
            };
            let by_path = match file_scope_cache.entry(r.file_id) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let mut m: HashMap<String, Vec<i64>> = HashMap::new();
                    for c in store.symbols_for_file(r.file_id)? {
                        let mut segs = match c.scope.as_deref() {
                            Some(s) => match xref_parse::parsed::decode_scope(s) {
                                Some(v) => v,
                                None => continue,
                            },
                            None => Vec::new(),
                        };
                        segs.push(c.name.clone());
                        m.entry(xref_parse::parsed::encode_scope(&segs))
                            .or_default()
                            .push(c.id);
                    }
                    e.insert(m)
                }
            };
            if let Some(ids) = by_path.get(enc) {
                let uniq: HashSet<i64> = ids.iter().copied().collect();
                if uniq.len() == 1 {
                    if let Some(id) = uniq.into_iter().next() {
                        enclosing_updates.push((r.id, id));
                    }
                }
            }
        }
        if std::env::var_os("XREF_TIMING").is_some() {
            eprintln!("[timing]   enclosing_updates={}", enclosing_updates.len());
        }
        store.apply_enclosing(&enclosing_updates)?;
        mark!("enclosing", t_enc);

        for r in &batch {
            let Some(candidates) = symbols_by_name.get(&r.name) else {
                report.unresolved += 1;
                continue;
            };
            if candidates.is_empty() {
                report.unresolved += 1;
                continue;
            }
            let reachable = reach_cache
                .entry(r.file_id)
                .or_insert_with(|| reachable_files(r.file_id, &include_map));

            // Short-circuiting evidence search: strongest evidence first.
            let mut scored: Vec<(i32, u32, i64)> = Vec::new();
            // 1a. Same file and same full enclosing scope: shadowing wins.
            if let Some(enc) = &r.enclosing_key {
                if let Some(ids) = sym_by_scope_name
                    .get(&r.file_id)
                    .and_then(|m| m.get(&(Some(enc.clone()), r.name.clone())))
                {
                    for id in ids {
                        scored.push((131, 0, *id));
                    }
                }
            }
            // 1b. Same file.
            if scored.is_empty() {
                collect_from_file(&mut scored, &by_file, r.file_id, &r.name, r.line, 101);
            }
            if scored.is_empty() {
                for fid in reachable.iter() {
                    collect_from_file(&mut scored, &by_file, *fid, &r.name, r.line, 51);
                }
            }
            if scored.is_empty() {
                if let Some(ids) = dir_of.get(&r.file_id).and_then(|d| by_dir.get(d)) {
                    for fid in ids {
                        collect_from_file(&mut scored, &by_file, *fid, &r.name, r.line, 21);
                    }
                    // Same-directory evidence is for module-level symbols only:
                    // another file's function local is not a candidate.
                    scored.retain(|c| {
                        meta_of
                            .get(&c.2)
                            .map(|m| m.container.is_none())
                            .unwrap_or(true)
                    });
                }
            }
            if scored.is_empty() && unique_names.contains(r.name.as_str()) {
                // Global evidence is module-level only: another function's local
                // is not a global candidate.
                for c in candidates.iter().filter(|c| c.container.is_none()) {
                    scored.push((11, c.line.abs_diff(r.line), c.id));
                }
            }
            // No local evidence and not globally unique: keep the global
            // (module-level) candidates as an explicit ambiguous set instead of
            // guessing.
            let mut no_evidence = false;
            if scored.is_empty() {
                for c in candidates.iter().filter(|c| c.container.is_none()) {
                    scored.push((1, c.line.abs_diff(r.line), c.id));
                }
                no_evidence = true;
            }
            if scored.is_empty() {
                report.unresolved += 1;
                continue;
            }
            // Uniform lexical-visibility rule: a local symbol only participates in
            // the exact named scope that contains it. Prefix matching would make an
            // outer function's local visible inside a nested one, which is wrong
            // for C/C++ and not modeled for Python closures / Java captures yet.
            scored.retain(|c| {
                if !meta_of.get(&c.2).map(|m| m.is_local).unwrap_or(false) {
                    return true;
                }
                meta_of.get(&c.2).and_then(|m| m.scope.as_deref()) == r.enclosing_key.as_deref()
            });
            if scored.is_empty() {
                report.unresolved += 1;
                continue;
            }
            // Kind evidence applies after every evidence branch collected its
            // candidates (never to invent a unique global candidate: that path
            // stays `ambiguous` through `no_evidence`).
            for c in &mut scored {
                c.0 += kind_bonus(
                    &r.kind,
                    meta_of.get(&c.2).map(|m| m.kind.as_str()).unwrap_or(""),
                );
            }
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
            // Best entry per symbol (a symbol may have several locations).
            let mut top: Vec<(i32, u32, i64)> = Vec::with_capacity(scored.len().min(16));
            for c in scored {
                if !top.iter().any(|o| o.2 == c.2) {
                    top.push(c);
                }
            }
            let best_score = top[0].0;
            let tied = top.iter().filter(|c| c.0 == best_score).count();
            let status = if no_evidence || tied > 1 {
                report.ambiguous += 1;
                STATUS_AMBIGUOUS
            } else {
                report.resolved += 1;
                STATUS_RESOLVED
            };
            // Keep the top candidates (deterministic order), rank 0 is primary.
            let candidate_count = top.len() as u32;
            let truncated = top.len() > 3;
            for (rank, c) in top.iter().take(3).enumerate() {
                updates.push(Resolution {
                    ref_id: r.id,
                    symbol_id: c.2,
                    rank: rank as i32,
                    status,
                    candidate_count: Some(candidate_count),
                    truncated,
                });
            }
            // Bound the resident resolution set: flush in batches.
            if updates.len() >= ref_batch {
                let ta = std::time::Instant::now();
                store.insert_resolution_plan(&updates)?;
                apply_mid += ta.elapsed();
                resolutions_total += updates.len();
                updates.clear();
            }
        }
    }

    let refs_wall = t_refs.elapsed();
    mark!("refs", t_refs);
    let t_apply = std::time::Instant::now();
    store.insert_resolution_plan(&updates)?;
    if std::env::var_os("XREF_TIMING").is_some() {
        eprintln!(
            "[timing]   bucket.index_total={:?} refs_total={:?}",
            d_index,
            t_refs.elapsed()
        );
    }
    store.finalize_resolution_plan()?;
    store.drop_refs_name_index()?;
    resolutions_total += updates.len();
    if std::env::var_os("XREF_TIMING").is_some() {
        let apply_all = apply_mid + t_apply.elapsed();
        eprintln!(
            "[timing]   resolutions_total={resolutions_total} refs_compute≈{:?} apply_all={apply_all:?}",
            refs_wall.saturating_sub(apply_mid)
        );
    }
    mark!("apply", t_apply);
    Ok(report)
}

/// Push all symbols named `name` defined in `file_id`, scored at `base`.
fn collect_from_file(
    scored: &mut Vec<(i32, u32, i64)>,
    by_file: &FileNameIndex,
    file_id: i64,
    name: &str,
    line: u32,
    base: i32,
) {
    if let Some(m) = by_file.get(&file_id) {
        if let Some(v) = m.get(name) {
            for (id, l) in v {
                scored.push((base, l.abs_diff(line), *id));
            }
        }
    }
}

/// Evidence bonus for the symbol kind a reference syntax implies.
fn kind_bonus(ref_kind: &str, sym_kind: &str) -> i32 {
    match ref_kind {
        "type" => match sym_kind {
            "class" | "struct" | "interface" | "enum" | "trait" | "type_alias" => 30,
            "constructor" => -30,
            "variable" | "field" => -10,
            _ => 0,
        },
        "call" => match sym_kind {
            "function" | "method" | "constructor" => 10,
            _ => 0,
        },
        _ => 0,
    }
}

/// Merge declaration-only symbols into a definition (or another declaration)
/// when they share a file or are connected through include/import edges.
/// Two independent definitions are never merged: they stay separate
/// candidates.
fn merge_declarations(
    store: &mut Store,
    include_map: &HashMap<i64, HashSet<i64>>,
) -> Result<usize> {
    let names = store.distinct_symbol_names()?;
    let mut merged = 0usize;
    for chunk in names.chunks(10_000) {
        let roles = store.symbol_file_roles_for_names(chunk)?;
        merged += merge_declarations_batch(store, include_map, roles)?;
    }
    Ok(merged)
}

fn merge_declarations_batch(
    store: &mut Store,
    include_map: &HashMap<i64, HashSet<i64>>,
    roles: Vec<crate::store::SymbolFileRole>,
) -> Result<usize> {
    #[derive(Default)]
    struct Info {
        name: String,
        kind: String,
        params: Option<String>,
        files: HashSet<i64>,
        has_decl: bool,
        has_def: bool,
    }
    let t_setup = std::time::Instant::now();
    let mut by_symbol: HashMap<i64, Info> = HashMap::new();
    for r in roles {
        let e = by_symbol.entry(r.symbol_id).or_default();
        e.name = r.name;
        e.kind = r.kind;
        if e.params.is_none() {
            e.params = r.params;
        }
        e.files.insert(r.file_id);
        e.has_decl |= r.has_decl;
        e.has_def |= r.has_def;
    }
    let mut groups: HashMap<(String, String), Vec<(i64, Info)>> = HashMap::new();
    for (id, info) in by_symbol {
        groups
            .entry((info.name.clone(), info.kind.clone()))
            .or_default()
            .push((id, info));
    }

    mark!("merge.setup", t_setup);
    let t_plan = std::time::Instant::now();
    // Pure planning first: never pick a target from a stale snapshot while
    // mutating. A declaration merges only into exactly one compatible,
    // connected definition; two independent definitions stay ambiguous.
    //
    // Connectivity is looked up through file adjacency (same file, direct
    // include, or reverse include) instead of scanning every definition, so
    // large name groups stay near-linear.
    let mut rev_include: HashMap<i64, HashSet<i64>> = HashMap::new();
    for (f, incs) in include_map {
        for i in incs {
            rev_include.entry(*i).or_default().insert(*f);
        }
    }
    let mut merges: Vec<(i64, i64)> = Vec::new(); // declaration -> definition
    for entries in groups.into_values() {
        let defs: Vec<(i64, &Info)> = entries
            .iter()
            .filter(|(_, i)| i.has_def)
            .map(|(id, i)| (*id, i))
            .collect();
        if defs.is_empty() {
            continue;
        }
        let mut def_by_file: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut def_params: HashMap<i64, Option<&str>> = HashMap::new();
        for (did, dinfo) in &defs {
            def_params.insert(*did, dinfo.params.as_deref());
            for f in &dinfo.files {
                def_by_file.entry(*f).or_default().push(*did);
            }
        }
        for (id, info) in &entries {
            if info.has_def || !info.has_decl {
                continue;
            }
            let mut compatible: HashSet<i64> = HashSet::new();
            'files: for f in &info.files {
                if collect_compatible(
                    def_by_file.get(f),
                    info.params.as_deref(),
                    &def_params,
                    &mut compatible,
                ) {
                    break 'files;
                }
                if let Some(incs) = include_map.get(f) {
                    for g in incs {
                        if collect_compatible(
                            def_by_file.get(g),
                            info.params.as_deref(),
                            &def_params,
                            &mut compatible,
                        ) {
                            break 'files;
                        }
                    }
                }
                if let Some(revs) = rev_include.get(f) {
                    for g in revs {
                        if collect_compatible(
                            def_by_file.get(g),
                            info.params.as_deref(),
                            &def_params,
                            &mut compatible,
                        ) {
                            break 'files;
                        }
                    }
                }
            }
            if compatible.len() == 1 {
                merges.push((*id, *compatible.iter().next().unwrap()));
            }
        }
    }
    mark!("merge.plan", t_plan);
    let n = merges.len();
    if std::env::var_os("XREF_TIMING").is_some() {
        eprintln!("[timing]   merge.count {n}");
    }
    let t_exec = std::time::Instant::now();
    store.merge_symbols_batch(&merges)?;
    mark!("merge.exec", t_exec);
    Ok(n)
}

/// Signature compatibility for declaration/definition merging. Only two
/// present and equal parameter lists are compatible: a missing list is never
/// evidence. (Variable declarations may be merged per kind in a later design.)
fn params_compatible(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(x), Some(y)) if x == y)
}

/// Add signature-compatible definition ids. Returns true once more than one
/// candidate exists (the caller can stop: only "exactly one" merges).
fn collect_compatible(
    ids: Option<&Vec<i64>>,
    params: Option<&str>,
    def_params: &HashMap<i64, Option<&str>>,
    compatible: &mut HashSet<i64>,
) -> bool {
    if let Some(ids) = ids {
        for did in ids {
            if params_compatible(params, def_params[did]) {
                compatible.insert(*did);
                if compatible.len() > 1 {
                    return true;
                }
            }
        }
    }
    false
}

/// Files reachable from `start` through include edges, within depth limit.
fn reachable_files(start: i64, include_map: &HashMap<i64, HashSet<i64>>) -> HashSet<i64> {
    let mut seen = HashSet::new();
    let mut queue = VecDeque::new();
    queue.push_back((start, 0usize));
    seen.insert(start);
    while let Some((f, depth)) = queue.pop_front() {
        if depth >= MAX_INCLUDE_DEPTH {
            continue;
        }
        if let Some(next) = include_map.get(&f) {
            for &n in next {
                if seen.insert(n) {
                    queue.push_back((n, depth + 1));
                }
            }
        }
    }
    seen
}

/// Map an include/import target to candidate file ids.
fn resolve_include_target(
    target: &str,
    quoted: bool,
    from_path: &str,
    path_to_id: &HashMap<String, i64>,
    basename_to_ids: &HashMap<String, Vec<i64>>,
) -> Vec<i64> {
    let mut out = Vec::new();
    let target_lc = target.to_lowercase().replace('\\', "/");
    let from_dir = from_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");

    // 1. Relative to the including file (quoted includes, python relative).
    if quoted || target_lc.starts_with('.') {
        let mut rel_dir = from_dir.to_string();
        let mut t = target_lc.as_str();
        while let Some(rest) = t.strip_prefix("../") {
            rel_dir = rel_dir
                .rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default();
            t = rest;
        }
        let t = t.trim_start_matches("./");
        let joined = if rel_dir.is_empty() {
            t.to_string()
        } else {
            format!("{rel_dir}/{t}")
        };
        if let Some(id) = path_to_id.get(&joined) {
            out.push(*id);
        }
        // Java-style dotted import: com.example.Foo -> com/example/Foo.java
        let dotted = joined.replace('.', "/");
        for suffix in [".java", ".kt", ".py"] {
            if let Some(id) = path_to_id.get(&(dotted.clone() + suffix)) {
                out.push(*id);
            }
        }
    }

    // 2. Exact path match anywhere (e.g. #include "system/core/libcutils/x.h").
    if let Some(id) = path_to_id.get(&target_lc) {
        out.push(*id);
    }
    // Path suffix match for directory-ish targets.
    if target_lc.ends_with('/') {
        for (p, id) in path_to_id {
            if p.starts_with(&target_lc) {
                out.push(*id);
            }
        }
    }

    // 3. Basename match (headers, modules).
    let base = target_lc.rsplit('/').next().unwrap_or(&target_lc);
    if let Some(ids) = basename_to_ids.get(base) {
        out.extend(ids);
    }
    // Java dotted imports: match by trailing path components.
    if target_lc.contains('.') && !target_lc.contains('/') {
        let as_path = target_lc.replace('.', "/");
        for (p, id) in path_to_id {
            if p.ends_with(&format!("{as_path}.java")) || p.ends_with(&format!("{as_path}.kt")) {
                out.push(*id);
            }
        }
    }

    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{FileInsert, Store};

    fn add_file(s: &mut Store, path: &str, doc_id: u32) -> i64 {
        s.insert_file(&FileInsert {
            doc_id,
            path,
            repo: None,
            lang: "c",
            size: 1,
            mtime: 1,
            hash: "h",
            is_ascii: true,
            content_pack: "content.bin",
            content_offset: 0,
            content_length: 1,
        })
        .unwrap()
    }

    fn setup() -> (tempfile::TempDir, Store, i64, i64, i64) {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::create(&dir.path().join("t.db")).unwrap();
        let main = add_file(&mut s, "src/main.c", 0);
        let util_h = add_file(&mut s, "src/util.h", 1);
        let other = add_file(&mut s, "other/thing.c", 2);

        let helper = s
            .upsert_symbol(
                "l1",
                "c::helper",
                None,
                "c",
                "helper",
                "function",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(helper, util_h, 0, 6, 1, 5, 1, 11, "definition")
            .unwrap();
        // A same-named symbol far away: must not win.
        let decoy = s
            .upsert_symbol(
                "l1",
                "c::helper::decoy",
                None,
                "c",
                "helper",
                "function",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(decoy, other, 10, 17, 2, 1, 2, 7, "definition")
            .unwrap();
        (dir, s, main, util_h, other)
    }

    #[test]
    fn resolves_through_include() {
        let (_d, mut s, main, _util, _other) = setup();
        s.insert_include(main, "util.h", true, "include", 1, 10)
            .unwrap();
        s.insert_ref(
            main,
            20,
            26,
            5,
            3,
            5,
            9,
            "helper",
            "call",
            None,
            "unresolved",
        )
        .unwrap();
        let rep = resolve(&mut s).unwrap();
        assert_eq!(rep.resolved, 1);
        // unresolved_refs is empty after resolution:
        assert!(s.unresolved_refs().unwrap().is_empty());
        // The resolved target is the one in util.h.
        let x = s.xref_at(main, 5, 3).unwrap();
        assert_eq!(x.status, STATUS_RESOLVED);
        assert_eq!(
            x.targets[0].location.as_ref().map(|l| l.path.as_str()),
            Some("src/util.h")
        );
    }

    #[test]
    fn same_file_wins() {
        let (_d, mut s, main, _util, _other) = setup();
        let local = s
            .upsert_symbol(
                "l1",
                "c::main::helper",
                None,
                "c",
                "helper",
                "function",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(local, main, 100, 107, 10, 1, 10, 7, "definition")
            .unwrap();
        s.insert_ref(
            main,
            200,
            206,
            20,
            3,
            20,
            9,
            "helper",
            "call",
            None,
            "unresolved",
        )
        .unwrap();
        resolve(&mut s).unwrap();
        let x = s.xref_at(main, 20, 3).unwrap();
        let d = &x.targets[0];
        let loc = d.location.as_ref().expect("definition location");
        assert_eq!(loc.path, "src/main.c");
        assert_eq!(loc.line, 10);
    }

    #[test]
    fn params_compatibility_is_conservative() {
        assert!(params_compatible(Some("(int x)"), Some("(int x)")));
        assert!(!params_compatible(Some("(int x)"), Some("(char *s)")));
        assert!(!params_compatible(None, None));
        assert!(!params_compatible(Some("(int)"), None));
        assert!(!params_compatible(None, Some("(int)")));
    }

    #[test]
    fn unresolved_when_no_candidate() {
        let (_d, mut s, main, _u, _o) = setup();
        s.insert_ref(
            main,
            10,
            16,
            1,
            1,
            1,
            8,
            "nosuch",
            "call",
            None,
            "unresolved",
        )
        .unwrap();
        let rep = resolve(&mut s).unwrap();
        assert_eq!(rep.resolved, 0);
        assert_eq!(rep.unresolved, 1);
    }
}
