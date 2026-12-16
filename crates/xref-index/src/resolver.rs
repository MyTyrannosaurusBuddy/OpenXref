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

use crate::store::{
    IncludePathIndex, RefRow, Resolution, Store, STATUS_AMBIGUOUS, STATUS_RESOLVED,
};

#[derive(Debug, Default, Clone)]
pub struct ResolveReport {
    pub refs: usize,
    pub resolved: usize,
    pub unresolved: usize,
    pub ambiguous: usize,
    /// Declaration/definition symbols merged by evidence.
    pub merged: usize,
    /// Still-unresolved refs reclassified as compiler/predefined syntax after
    /// the normal resolver failed to find any project definition.
    pub syntax_unsupported: usize,
}

/// Names that are compiler syntax/predefined rather than project symbols.
/// They are only reclassified after normal resolution proves there is no
/// definition for them; `__builtin_*` stays broad on purpose because a project
/// definition must win when one exists.
fn is_syntax_only_name(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "__func__",
        "__FUNCTION__",
        "__PRETTY_FUNCTION__",
        "__FILE__",
        "__LINE__",
        "__DATE__",
        "__TIME__",
        "__cplusplus",
        "__STDC__",
        "__STDC_VERSION__",
        "__GNUC__",
        "__clang__",
        "__x86_64__",
        "__aarch64__",
        "__arm__",
        "__arm64__",
        "__APPLE__",
        "__MACH__",
        "__LP64__",
        "__ILP32__",
        "__OBJC__",
        "__attribute__",
        "__attribute",
        "__extension__",
        "__asm__",
        "__volatile__",
        "__inline__",
        "__restrict__",
    ];
    name.starts_with("__builtin_") || NAMES.contains(&name)
}

fn mark_unresolved_syntax_refs(store: &mut Store) -> Result<usize> {
    let mut after_id = 0i64;
    let mut candidates: Vec<(i64, String)> = Vec::new();
    loop {
        let batch = store.unresolved_refs_after(after_id, 1000)?;
        if batch.is_empty() {
            break;
        }
        after_id = batch.last().unwrap().id;
        for r in batch {
            if is_syntax_only_name(&r.name) {
                candidates.push((r.id, r.name));
            }
        }
    }
    let mut has_definition: HashMap<String, bool> = HashMap::new();
    let mut ids: Vec<i64> = Vec::new();
    for (id, name) in candidates {
        let defined = match has_definition.get(&name) {
            Some(v) => *v,
            None => {
                let v = store.name_has_definition(&name)?;
                has_definition.insert(name.clone(), v);
                v
            }
        };
        if !defined {
            ids.push(id);
        }
    }
    store.mark_refs_unsupported(&ids)
}

/// Everything the resolver needs per symbol id, stored once.
struct SymbolMeta {
    kind: String,
    container: Option<String>,
    is_local: bool,
    scope: Option<String>,
    file_id: i64,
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

/// Case-sensitive directory identity. Two directories that differ only by case
/// are different modules; lower-casing would leak same-directory evidence.
fn directory_buckets(
    paths: &HashMap<i64, String>,
) -> (HashMap<i64, String>, HashMap<String, Vec<i64>>) {
    let mut dir_of: HashMap<i64, String> = HashMap::new();
    let mut by_dir: HashMap<String, Vec<i64>> = HashMap::new();
    for (id, p) in paths {
        let dir = p
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        by_dir.entry(dir.clone()).or_default().push(*id);
        dir_of.insert(*id, dir);
    }
    (dir_of, by_dir)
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
    let languages = store.file_languages()?;

    let include_index = IncludePathIndex::from_paths(&paths);
    let (dir_of, by_dir) = directory_buckets(&paths);

    // Direct include edges: file -> set of included files.
    let mut include_map: HashMap<i64, HashSet<i64>> = HashMap::new();
    for (file_id, target, quoted) in &includes {
        let from_path = match paths.get(file_id) {
            Some(p) => p,
            None => continue,
        };
        let targets = resolve_include_target(
            target,
            *quoted,
            from_path,
            &include_index,
            languages.get(file_id).map(String::as_str),
        );
        include_map.entry(*file_id).or_default().extend(targets);
    }

    // Merge declaration/definition pairs that share a file or are connected
    // by include/import edges. Unrelated same-named symbols stay separate.
    let t_merge = std::time::Instant::now();
    let merged = merge_declarations(store, &include_map)?;
    mark!("merge", t_merge);
    let symbols_by_name = store.symbols_by_name()?;
    if std::env::var_os("XREF_TIMING").is_some() {
        eprintln!("[timing]   symbols_by_name={}", symbols_by_name.len());
    }

    // Backfill enclosing_symbol_id from the recorded scope path: the symbol
    // whose own full path (scope + name) equals the enclosing path. Ambiguous
    // paths stay NULL; never inferred from the nearest line.
    let mut sym_by_scope_name: ScopeIndex = HashMap::new();
    let mut sym_by_path: HashMap<i64, HashMap<String, Vec<i64>>> = HashMap::new();
    for c in symbols_by_name.values().flatten() {
        let scope_segs = match c.scope.as_deref() {
            Some(s) => match xref_parse::parsed::decode_scope(s) {
                Some(v) => v,
                // Corrupt scope: give this symbol no enclosing evidence.
                None => continue,
            },
            None => Vec::new(),
        };
        sym_by_scope_name
            .entry(c.file_id)
            .or_default()
            .entry((c.scope.clone(), c.name.clone()))
            .or_default()
            .push(c.id);
        let mut segs = scope_segs;
        segs.push(c.name.clone());
        let enc = xref_parse::parsed::encode_scope(&segs);
        sym_by_path
            .entry(c.file_id)
            .or_default()
            .entry(enc)
            .or_default()
            .push(c.id);
    }
    // Per-file name index: file_id -> name -> [(symbol_id, line)].
    let mut by_file: FileNameIndex = HashMap::new();
    // One entry per symbol id instead of four cloned maps.
    let mut meta_of: HashMap<i64, SymbolMeta> = HashMap::new();
    for c in symbols_by_name.values().flatten() {
        meta_of.entry(c.id).or_insert_with(|| SymbolMeta {
            kind: c.kind.clone(),
            container: c.container.clone(),
            is_local: c.is_local,
            scope: c.scope.clone(),
            file_id: c.file_id,
        });
        by_file
            .entry(c.file_id)
            .or_default()
            .entry(c.name.clone())
            .or_default()
            .push((c.id, c.line));
    }
    // Global uniqueness considers module-level symbols only: a function local
    // with the same name must not make a module symbol look ambiguous.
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

    let mut updates: Vec<Resolution> = Vec::new();
    if std::env::var_os("XREF_TIMING").is_some() {
        eprintln!(
            "[timing]   structures: symbols_by_name={} by_file={} kind_of={} container_of={} local_of={} scope_of={} sym_by_scope_name={} sym_by_path={} unique_names={}",
            symbols_by_name.len(),
            by_file.len(),
            meta_of.len(),
            0,
            0,
            0,
            sym_by_scope_name.len(),
            sym_by_path.len(),
            unique_names.len()
        );
    }
    let mut resolutions_total = 0usize;
    let mut apply_mid = std::time::Duration::ZERO;
    let mut report = ResolveReport {
        refs: 0,
        merged,
        ..Default::default()
    };
    let mut reach_cache: HashMap<i64, HashSet<i64>> = HashMap::new();
    let t_refs = std::time::Instant::now();

    let mut after_id = 0i64;
    loop {
        let batch = store.unresolved_refs_after(after_id, ref_batch)?;
        if batch.is_empty() {
            break;
        }
        after_id = batch.last().unwrap().id;
        report.refs += batch.len();

        // Enclosing backfill for this batch; the batch is released at the end
        // of the iteration.
        let t_enc = std::time::Instant::now();
        let mut enclosing_updates: Vec<(i64, i64)> = Vec::new();
        for r in &batch {
            let Some(enc) = &r.enclosing_key else {
                continue;
            };
            if let Some(ids) = sym_by_path.get(&r.file_id).and_then(|m| m.get(enc)) {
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
            // Every layer is filtered for lexical visibility BEFORE deciding
            // it found nothing, so an invisible local never hides a weaker
            // but visible layer.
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
            retain_visible(&mut scored, r, &meta_of);
            // 1b. Same file.
            if scored.is_empty() {
                collect_from_file(&mut scored, &by_file, r.file_id, &r.name, r.line, 101);
                retain_visible(&mut scored, r, &meta_of);
            }
            if scored.is_empty() {
                for fid in reachable.iter() {
                    collect_from_file(&mut scored, &by_file, *fid, &r.name, r.line, 51);
                }
                retain_visible(&mut scored, r, &meta_of);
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
                    retain_visible(&mut scored, r, &meta_of);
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
            let mut seen_ids: HashSet<i64> = HashSet::with_capacity(scored.len().min(16));
            for c in scored {
                if seen_ids.insert(c.2) {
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
                store.apply_resolutions(&updates)?;
                apply_mid += ta.elapsed();
                resolutions_total += updates.len();
                updates.clear();
            }
        }
    }

    let refs_wall = t_refs.elapsed();
    mark!("refs", t_refs);
    let t_apply = std::time::Instant::now();
    store.apply_resolutions(&updates)?;
    resolutions_total += updates.len();
    if std::env::var_os("XREF_TIMING").is_some() {
        let apply_all = apply_mid + t_apply.elapsed();
        eprintln!(
            "[timing]   resolutions_total={resolutions_total} refs_compute≈{:?} apply_all={apply_all:?}",
            refs_wall.saturating_sub(apply_mid)
        );
    }
    mark!("apply", t_apply);

    // Compiler/predefined names are only converted after the normal resolver
    // had a chance to link them to a real project definition.
    let t_syntax = std::time::Instant::now();
    let syntax_unsupported = mark_unresolved_syntax_refs(store)?;
    report.syntax_unsupported = syntax_unsupported;
    report.unresolved = report.unresolved.saturating_sub(syntax_unsupported);
    mark!("syntax_unsupported", t_syntax);

    Ok(report)
}

/// Drop candidates that are not lexically visible from the reference.
///
/// A function-local symbol is visible only in its own file and its exact
/// named scope: matching the scope string alone would let a same-named local
/// from another file pass (scope paths do not include the file). Prefix
/// matching is deliberately not used: an outer function's local is not
/// visible inside a nested one (C/C++), and Python closures / Java captures
/// are not modeled.
fn retain_visible(
    scored: &mut Vec<(i32, u32, i64)>,
    r: &RefRow,
    meta_of: &HashMap<i64, SymbolMeta>,
) {
    scored.retain(|c| {
        let Some(m) = meta_of.get(&c.2) else {
            return true;
        };
        !m.is_local || (m.file_id == r.file_id && m.scope.as_deref() == r.enclosing_key.as_deref())
    });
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

/// Per-symbol declaration/definition evidence used by the merge planner.
#[derive(Default)]
struct MergeInfo {
    lang: String,
    name: String,
    kind: String,
    params: Option<String>,
    /// Encoded enclosing scope path (empty string for the global scope).
    scope: Option<String>,
    internal_linkage: bool,
    files: HashSet<i64>,
    has_decl: bool,
    has_def: bool,
}

/// Merge declaration-only symbols into a definition (or another declaration)
/// when they share a file or are connected through include/import edges.
/// Two independent definitions are never merged: they stay separate
/// candidates.
fn merge_declarations(
    store: &mut Store,
    include_map: &HashMap<i64, HashSet<i64>>,
) -> Result<usize> {
    let t_setup = std::time::Instant::now();
    let mut by_symbol: HashMap<i64, MergeInfo> = HashMap::new();
    for r in store.symbol_file_roles()? {
        let e = by_symbol.entry(r.symbol_id).or_default();
        e.lang = r.lang;
        e.name = r.name;
        e.kind = r.kind;
        if e.params.is_none() {
            e.params = r.params;
        }
        e.scope = r.scope;
        e.internal_linkage = r.internal_linkage;
        e.files.insert(r.file_id);
        e.has_decl |= r.has_decl;
        e.has_def |= r.has_def;
    }
    // A declaration and a definition merge only inside the same language,
    // name, kind, scope and linkage class. Never across a language boundary.
    let mut groups: HashMap<(String, String, String), Vec<(i64, MergeInfo)>> = HashMap::new();
    for (id, info) in by_symbol {
        groups
            .entry((info.lang.clone(), info.name.clone(), info.kind.clone()))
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
        let defs: Vec<(i64, &MergeInfo)> = entries
            .iter()
            .filter(|(_, i)| i.has_def)
            .map(|(id, i)| (*id, i))
            .collect();
        if defs.is_empty() {
            continue;
        }
        let mut def_by_file: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut def_meta: HashMap<i64, &MergeInfo> = HashMap::new();
        for (did, dinfo) in &defs {
            def_meta.insert(*did, dinfo);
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
                if collect_compatible(def_by_file.get(f), info, &def_meta, &mut compatible) {
                    break 'files;
                }
                // File-internal linkage is never carried across include
                // edges: only the same file may merge.
                if info.internal_linkage {
                    continue;
                }
                if let Some(incs) = include_map.get(f) {
                    for g in incs {
                        if collect_compatible(def_by_file.get(g), info, &def_meta, &mut compatible)
                        {
                            break 'files;
                        }
                    }
                }
                if let Some(revs) = rev_include.get(f) {
                    for g in revs {
                        if collect_compatible(def_by_file.get(g), info, &def_meta, &mut compatible)
                        {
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

/// Add definition ids that can stand for `decl`: same language, scope,
/// linkage class and (present, equal) parameter list.
fn collect_compatible(
    ids: Option<&Vec<i64>>,
    decl: &MergeInfo,
    def_meta: &HashMap<i64, &MergeInfo>,
    compatible: &mut HashSet<i64>,
) -> bool {
    if let Some(ids) = ids {
        for did in ids {
            let Some(d) = def_meta.get(did) else {
                continue;
            };
            if d.lang == decl.lang
                && d.scope == decl.scope
                && d.internal_linkage == decl.internal_linkage
                && (match decl.kind.as_str() {
                    "function" | "method" | "constructor" => {
                        params_compatible(decl.params.as_deref(), d.params.as_deref())
                    }
                    _ => true,
                })
            {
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

/// Upper bound on include candidates returned to one click. Truncation is
/// explicit in [`IncludeResolution`]; it is never presented as resolved.
pub const MAX_INCLUDE_CANDIDATES: usize = 64;

#[derive(Debug, Clone)]
pub struct IncludeResolution {
    pub paths: Vec<String>,
    pub truncated: bool,
}

/// Map an include/import target to candidate file ids.
/// Resolve one include/import target against the current snapshot. Used by
/// the read-only include-link endpoint; the index itself stores only the raw
/// edge, not a per-query materialized target. The path index is cached on the
/// Store, so repeated clicks do not rebuild the whole table.
pub fn resolve_include_paths(
    store: &Store,
    file_id: i64,
    target: &str,
    quoted: bool,
    lang: Option<&str>,
) -> Result<IncludeResolution> {
    let index = store.include_index()?;
    let Some(from_path) = index.path(file_id) else {
        return Ok(IncludeResolution {
            paths: Vec::new(),
            truncated: false,
        });
    };
    let ids = resolve_include_target(target, quoted, from_path, index, lang);
    let mut out: Vec<String> = ids
        .into_iter()
        .filter_map(|id| index.path(id).map(str::to_string))
        .collect();
    out.sort();
    out.dedup();
    let truncated = out.len() > MAX_INCLUDE_CANDIDATES;
    out.truncate(MAX_INCLUDE_CANDIDATES);
    Ok(IncludeResolution {
        paths: out,
        truncated,
    })
}

fn resolve_include_target(
    target: &str,
    quoted: bool,
    from_path: &str,
    index: &IncludePathIndex,
    lang: Option<&str>,
) -> Vec<i64> {
    let mut out = Vec::new();
    // Preserve case: on Linux Foo.h and foo.h are different snapshot files.
    let target = target.replace('\\', "/");
    let from_dir = from_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");

    // Java/Kotlin dotted imports are syntax-specific: resolve only the
    // package-qualified source candidates before generic path/basename lookup,
    // so unrelated resources such as `com.example.json` cannot win.
    if matches!(lang, Some("java") | Some("kotlin"))
        && target.contains('.')
        && !target.contains('/')
    {
        let mut out = dotted_import_candidates(&target, index);
        out.sort_unstable();
        out.dedup();
        return out;
    }

    // 1. Relative to the including file (quoted includes, python relative).
    if quoted || target.starts_with('.') {
        let mut rel_dir = from_dir.to_string();
        let mut t = target.as_str();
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
        if let Some(id) = index.exact(&joined) {
            out.push(id);
        }
        // Java-style dotted import: com.example.Foo -> com/example/Foo.java
        let dotted = joined.replace('.', "/");
        for suffix in [".java", ".kt", ".py"] {
            if let Some(id) = index.exact(&(dotted.clone() + suffix)) {
                out.push(id);
            }
        }
    }

    // 2. Exact path match anywhere (e.g. #include "system/core/libcutils/x.h").
    if let Some(id) = index.exact(&target) {
        out.push(id);
    }
    // A directory-qualified include must match the complete suffix. Use the
    // basename bucket so the work is bounded by same-named candidates, not
    // every file in the snapshot. Do not degrade <mach/port.h> to unrelated
    // ipc/port.h files.
    let base = target.rsplit('/').next().unwrap_or(&target);
    let has_directory = target.contains('/');
    if has_directory {
        let suffix = format!("/{target}");
        for id in index.basename(base) {
            if index
                .path(*id)
                .map(|path| path.ends_with(&suffix))
                .unwrap_or(false)
            {
                out.push(*id);
            }
        }
        out.sort_unstable();
        out.dedup();
        if !out.is_empty() {
            return out;
        }
        // No path-qualified match: keep the result unresolved rather than
        // inventing a basename candidate from another directory.
        return out;
    }
    // Path prefix match for directory-ish targets.
    if target.ends_with('/') {
        for (id, path) in index.all() {
            if path.starts_with(&target) {
                out.push(*id);
            }
        }
    }

    // 3. Basename match only for unqualified headers/modules.
    out.extend_from_slice(index.basename(base));
    // Java dotted imports: match by trailing path components. Use the
    // `Foo.java`/`Foo.kt` basename buckets, then verify the complete dotted
    // suffix; do not rescan every path for each import.
    if out.is_empty()
        && target.contains('.')
        && !target.contains('/')
        && !is_known_file_target(&target)
    {
        out.extend(dotted_import_candidates(&target, index));
    }

    out.sort_unstable();
    out.dedup();
    out
}

fn dotted_import_candidates(target: &str, index: &IncludePathIndex) -> Vec<i64> {
    let mut out = Vec::new();
    let as_path = target.replace('.', "/");
    let leaf = target.rsplit('.').next().unwrap_or(target);
    for ext in [".java", ".kt"] {
        let base = format!("{leaf}{ext}");
        let suffix = format!("{as_path}{ext}");
        let bounded_suffix = format!("/{suffix}");
        for id in index.basename(&base) {
            if index
                .path(*id)
                .map(|path| path == suffix || path.ends_with(&bounded_suffix))
                .unwrap_or(false)
            {
                out.push(*id);
            }
        }
    }
    out
}

fn is_known_file_target(target: &str) -> bool {
    let ext = target.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    matches!(
        ext,
        "h" | "hpp"
            | "hh"
            | "hxx"
            | "c"
            | "cc"
            | "cpp"
            | "cxx"
            | "m"
            | "mm"
            | "py"
            | "java"
            | "kt"
            | "rs"
            | "js"
            | "ts"
            | "tsx"
            | "jsx"
            | "txt"
            | "md"
            | "json"
            | "xml"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{FileInsert, Store};

    #[test]
    fn directory_buckets_preserve_case() {
        let paths = HashMap::from([
            (1, "src/Foo/use.c".to_string()),
            (2, "src/foo/use.c".to_string()),
        ]);
        let (dir_of, by_dir) = directory_buckets(&paths);
        assert_eq!(dir_of[&1], "src/Foo");
        assert_eq!(dir_of[&2], "src/foo");
        assert_ne!(dir_of[&1], dir_of[&2]);
        assert_eq!(by_dir.get("src/Foo"), Some(&vec![1]));
        assert_eq!(by_dir.get("src/foo"), Some(&vec![2]));
    }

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
    fn local_shadow_does_not_hide_include_evidence() {
        let (_d, mut s, main, util_h, _other) = setup();
        // extern int count; in util.h (module-level declaration).
        let global = s
            .upsert_symbol(
                "l1",
                "c::util.h::count",
                None,
                "c",
                "count",
                "variable",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(global, util_h, 0, 6, 2, 5, 2, 11, "declaration")
            .unwrap();
        // int count; local to foo() in main.c: not visible from bar().
        let foo_scope = xref_parse::parsed::encode_scope(&["foo".to_string()]);
        let local = s
            .upsert_symbol(
                "l1",
                "c::main.c::foo::count",
                None,
                "c",
                "count",
                "variable",
                Some("foo"),
                None,
                None,
                Some(&foo_scope),
                true,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(local, main, 10, 15, 3, 5, 3, 10, "definition")
            .unwrap();
        s.insert_include(main, "util.h", true, "include", 1, 10)
            .unwrap();
        // bar() uses count: the invisible local must not short-circuit the
        // include layer.
        let bar_scope = xref_parse::parsed::encode_scope(&["bar".to_string()]);
        s.insert_ref(
            main,
            30,
            35,
            5,
            3,
            5,
            8,
            "count",
            "use",
            Some(&bar_scope),
            "unresolved",
        )
        .unwrap();
        resolve(&mut s).unwrap();
        let x = s.xref_at(main, 5, 3).unwrap();
        assert_eq!(x.status, STATUS_RESOLVED);
        assert_eq!(
            x.targets[0].location.as_ref().map(|l| l.path.as_str()),
            Some("src/util.h")
        );
    }

    #[test]
    fn cross_file_local_with_same_scope_is_not_visible() {
        let (_d, mut s, main, _util, other) = setup();
        // foo() in other/thing.c has a local count; main.c includes it.
        let foo_scope = xref_parse::parsed::encode_scope(&["foo".to_string()]);
        let foreign = s
            .upsert_symbol(
                "l1",
                "c::thing.c::foo::count",
                None,
                "c",
                "count",
                "variable",
                Some("foo"),
                None,
                None,
                Some(&foo_scope),
                true,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(foreign, other, 10, 15, 3, 5, 3, 10, "definition")
            .unwrap();
        s.insert_include(main, "thing.c", true, "include", 1, 10)
            .unwrap();
        // A reference inside foo() of main.c: same scope name, other file.
        s.insert_ref(
            main,
            30,
            35,
            5,
            3,
            5,
            8,
            "count",
            "use",
            Some(&foo_scope),
            "unresolved",
        )
        .unwrap();
        resolve(&mut s).unwrap();
        let x = s.xref_at(main, 5, 3).unwrap();
        assert_ne!(
            x.status, STATUS_RESOLVED,
            "a local from another file must not match by scope name alone"
        );
        assert_eq!(x.status, crate::store::STATUS_UNRESOLVED);
    }

    #[test]
    fn duplicate_locations_yield_one_candidate() {
        let (_d, mut s, main, _util, _other) = setup();
        // One symbol, two locations: collected twice on the same evidence layer.
        let twin = s
            .upsert_symbol(
                "l1",
                "c::main::twin",
                None,
                "c",
                "twin",
                "function",
                None,
                None,
                None,
                None,
                false,
                "tree-sitter",
            )
            .unwrap();
        s.insert_symbol_location(twin, main, 0, 4, 1, 5, 1, 9, "definition")
            .unwrap();
        s.insert_symbol_location(twin, main, 20, 24, 2, 5, 2, 9, "declaration")
            .unwrap();
        s.insert_ref(
            main,
            100,
            104,
            10,
            3,
            10,
            7,
            "twin",
            "call",
            None,
            "unresolved",
        )
        .unwrap();
        resolve(&mut s).unwrap();
        let x = s.xref_at(main, 10, 3).unwrap();
        assert_eq!(x.status, STATUS_RESOLVED);
        assert_eq!(x.targets.len(), 1, "one target per symbol id");
        assert_eq!(x.candidate_count, Some(1), "one candidate per symbol id");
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

    #[test]
    fn warm_qualified_include_uses_basename_bucket() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::create(&dir.path().join("t.db")).unwrap();
        let main = add_file(&mut s, "src/main.c", 0);
        for i in 0..2_000u32 {
            add_file(&mut s, &format!("d{i}/x{i}.h"), i + 1);
        }
        add_file(&mut s, "osfmk/mach/port.h", 2_001);
        add_file(&mut s, "osfmk/ipc/port.h", 2_002);

        // Build the shared index once, then measure warm lookups. The
        // qualified target must be bounded by the `port.h` basename bucket,
        // not a scan of all 2002 paths.
        let first = resolve_include_paths(&s, main, "mach/port.h", false, None).unwrap();
        assert_eq!(first.paths, vec!["osfmk/mach/port.h"]);
        let start = std::time::Instant::now();
        for _ in 0..100 {
            let res = resolve_include_paths(&s, main, "mach/port.h", false, None).unwrap();
            assert_eq!(res.paths, vec!["osfmk/mach/port.h"]);
        }
        let elapsed = start.elapsed();
        eprintln!("qualified include warm 100x = {elapsed:?} over 2002 files");
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "warm qualified lookup should not scan all paths: {elapsed:?}"
        );
    }

    #[test]
    fn dotted_java_import_uses_basename_bucket() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::create(&dir.path().join("t.db")).unwrap();
        let main = add_file(&mut s, "src/Main.java", 0);
        for i in 0..2_000u32 {
            add_file(&mut s, &format!("pkg{i}/Thing{i}.java"), i + 1);
        }
        add_file(&mut s, "com/example/Foo.java", 2_001);
        add_file(&mut s, "com/example/Bar.kt", 2_002);
        add_file(&mut s, "notcom/example/Foo.java", 2_003);
        add_file(&mut s, "notorg/example/Foo.java", 2_004);
        add_file(&mut s, "com/example/json.java", 2_005);
        add_file(&mut s, "assets/com.example.json", 2_006);
        add_file(&mut s, "com.example.json", 2_007);
        add_file(&mut s, "only.example.json", 2_008);

        let res = resolve_include_paths(&s, main, "com.example.Foo", false, None).unwrap();
        assert_eq!(res.paths, vec!["com/example/Foo.java"]);
        let res = resolve_include_paths(&s, main, "com.example.Bar", false, None).unwrap();
        assert_eq!(res.paths, vec!["com/example/Bar.kt"]);
        // Java can have a type whose simple name has a file-like extension;
        // the unrelated resource basename must not win.
        let res = resolve_include_paths(&s, main, "com.example.json", false, Some("java")).unwrap();
        assert_eq!(res.paths, vec!["com/example/json.java"]);
        let res =
            resolve_include_paths(&s, main, "only.example.json", false, Some("java")).unwrap();
        assert!(
            res.paths.is_empty(),
            "unrelated root resource must not satisfy a Java import"
        );
        // Only the wrong-package file exists: package boundary must not match.
        let res = resolve_include_paths(&s, main, "org.example.Foo", false, None).unwrap();
        assert!(res.paths.is_empty(), "unexpected: {:?}", res.paths);

        let start = std::time::Instant::now();
        for _ in 0..100 {
            let res = resolve_include_paths(&s, main, "com.example.Foo", false, None).unwrap();
            assert_eq!(res.paths, vec!["com/example/Foo.java"]);
        }
        let elapsed = start.elapsed();
        eprintln!("dotted include warm 100x = {elapsed:?} over 2002 files");
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "dotted import must use the basename bucket: {elapsed:?}"
        );
    }

    #[test]
    fn union_keeps_legacy_kind_bonus_for_in_place_upgrade() {
        // #54: keep the pre-union ranking bonus so an index upgraded in place
        // resolves candidates the same way as a fresh build of the same binary.
        assert_eq!(kind_bonus("type", "struct"), 30);
        assert_eq!(kind_bonus("type", "union"), 0);
        assert_eq!(kind_bonus("call", "union"), 0);
    }
}
