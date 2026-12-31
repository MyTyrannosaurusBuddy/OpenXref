# Opt-in retained 固定代单目录首父链历史 HTTP 适配（#236 / #34）

`crates/xref-server/src/retained_http.rs` 在 #234 的二十三条 retained 读路由
基础上新增显式库构造器，挂载既有单目录首父链历史路由
`GET /api/v1/directory/history`（#92/#93/#226，docs/api-v1 §4.6）：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；directory
  history 与其余无 deadline 路由不受该 deadline 影响）。
- `..._directory_history_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一二十四条路由，显式配置 search 执行期 deadline（对照/零 deadline 注入）；
  directory history 无搜索期限。

既有四十个构造器（#191 至 #234 的默认/显式 deadline 构造器）保持原路径集
不变（`directory/history` 仍 404），前二十三条路由集保持（#234 新增文件近期
历史保留）；不改变默认 `serve()`、`AppState`、默认 Router、
`V1DirectoryHistory`/strict query validator/`ApiQuery`、`v1_directory_history_in`、
`directory_first_parent_history_for_snapshot`、`DirectoryHistoryOptions`、既有
typed history error mapping、#194/#221 分页历史 session、#234 文件近期历史、
CLI/MCP/Web、OpenAPI/schema、索引格式、管理/GC/部署；不是
`/api/v1/directory/history/pages`（不创建 session/cursor），无请求 root/commit
参数、无 live HEAD/worktree/CURRENT fallback、无 fetch/写操作/lazy fetch。

- **固定授权 repo_root**：`RetainedService::new` 已要求非空固定 `repo_root`；
  本构造器复用 `RetainedService.repo_root`，在 admission 前捕获 prepared
  generation pool ownership，并在 worker 内调用既有
  `v1_directory_history_in(searcher, p, Some(repo_root))`。固定代选择
  `prepare_request(Pinned(raw))` 在准入前完成；无冷加载/默认代/CURRENT 回退。
- **严格 query 校验（实际既有 `validate_directory_history_query_parameters`）**：
  仅接受四个参数 `snapshot_id`、`path`、`max_commits_scanned`、
  `max_output_bytes`；未知键（含 `limit`/`cursor`/`repo`/`root`/`commit`/`max_limit`/
  percent-encoded 变体）、重复 decoded key（含编码变体）、malformed percent/
  invalid UTF-8 key 或 value 均在 admission 前 typed 400 `bad_request`。键值只
  校验一次，不写回、不二次解码；保留一次 form/percent 解码（`+`→空格、
  字面 `+` 需 `%2B`、`%25`→`%`、`%2525`→`%25`）。
- **path/budgets**：`path` 为字面规范化 repo 相对目录（非空、<=4096 UTF8
  bytes、非空段、无绝对/`..` traversal/控制字符/反斜杠等，按既有库
  `validate_path`，不 trim/NFC 归一/basename 或前缀模糊匹配）。`
  max_commits_scanned` 默认 256、严格 ASCII decimal 1..=4096；`
  max_output_bytes` 默认 262144、严格 ASCII decimal 1..=1048576；允许 leading
  zeros（含长零串），空/符号/小数/负/非数字/溢出/越界 400 `bad_request`，不
  clamp；超出在 handler/v1_directory_history_in 中校验（合法 extractor 之后）。
- **pin**：缺失/空/纯 Rust `trim()` 空白为 400 `bad_request`；任何非空 raw pin
  （含前后空白/padded/换行/NBSP 等）保持字面不 trim，`Pinned` 在 admission 前
  匹配 resident generation；错/旧/非驻留 pin 为 409 `snapshot_mismatch`（typed
  envelope，无 entries/recorded_commit，无 Default/CURRENT fallback/冷加载），
  且先于 path/budget/root/Git 校验。strict query validator 先于 pin 选择（未知/
  重复/编码错误即 400；与既有默认路由顺序一致）。
- **HEAD 显式 405（与 #234 文件历史 GET fallback 明确不同）**：本路由挂
  `.head(super::v1_directory_history_head_not_allowed)`，HEAD 恒返回 405 +
  `Allow: GET` + 空 body，且**零 selection/admission/queue/Git/读工作**（即使
  query malformed、pin 错误、worker/queue 饱和、非 Git root 也仍 405）；POST/
  PUT/DELETE/PATCH/OPTIONS 为 405；错误仅在 GET 上返回 typed JSON。同一新构造器
  的 `GET /api/v1/file/history` 保留 #234 的 HEAD GET fallback（200/同
  Content-Type/Length/空 body，真实 handler 执行），两者差异明确测试。
- **成功 200**：完全复用既有 `v1_directory_history_in` 闭集字段
  `snapshot_id,recorded_commit,path,max_commits_scanned,max_output_bytes,entries,commits_scanned,output_bytes,has_next,range_exhausted,complete,truncated,shallow,renames_followed=false,rename_boundary_note,incomplete_reasons`
  （与 docs/api-v1 §4.6/#226 一致）；每条 entry 恰 7 字段 `commit,parents,
  author_name,author_email,author_time,committer_time,subject`，原样元数据不
  重排/不重算 output bytes/partial flags。记录 commit 来自 pinned generation
  manifest 的 clean `source_revision`；仅比较每个 first-parent 链提交与其首个
  父提交的同字面路径 tree OID（`ls-tree` tree OID；不读 blob）。merge 仅在相对
  首父 tree 变化时记录（相对第二父变化但首父不变不记录）；side-only 提交不
  进入 first-parent 链；目录 create/delete/recreate/rename 按字面路径记录
  （rename 不跟随，旧路径在后续代不存在；新路径从 rename 后开始）。
- **预算/浅仓/错误**：`max_commits_scanned` S 与 S-1 边界、byte cap 恰好/少 1/
  1-byte 空 partial/组合预算均 200 partial（`has_next`/`range_exhausted`/
  `complete`/`truncated`/`commits_scanned`/`output_bytes`/`incomplete_reasons`
  原样）；浅仓 200 `shallow=true`/`complete=false` 且 `shallow_repository`，
  scan cap 叠加 `commit_scan_limit_reached`。409：dirty/unknown/legacy/nonGit/
  invalid recorded commit -> `snapshot_revision_unavailable`；固定授权 root
  missing/mismatch/nonGit -> `history_repository_unavailable`；partialClone/
  promisor -> `history_repository_unsupported`；missing local parent commit/
  recorded tree object -> `history_object_missing`；404：recorded commit 缺
  directory/missing path/non-tree（file blob/symlink 120000/gitlink 160000） ->
  `not_found`；Git unsupported -> 500 `history_git_unsupported`；内部 malformed/
  Git command -> 500 sanitized `internal`；错误 envelope 闭集 `{error,code,
  retryable}`，不伪造不可达错误。
- **真实测试**：`crates/xref-server/tests/retained_http_directory_history.rs`
  （真实本地 Git 2.53.0.windows.2；禁止远程）：
  1. `retained_http_directory_history_real_git_abcd_first_parent_oracle_parity_pins_caps_and_literals`：
     真实 clean Git A/B/C/D + merge（M1 相对首父变化记录；M2 `-s ours` 首父
     不变但相对第二父变化不记录；side 提交不记录）、delete/recreate/rename
     （旧路径 A/B 有历史，C/D 404；新路径从 rename 开始）、无关祖先扫描、
     live HEAD E 与 dirty worktree 不影响 pinned D；独立 raw Git
     `rev-list --first-parent --max-count`/`ls-tree` tree OID/`cat-file commit`
     oracle 对拍 + same-pin default HTTP exact JSON/bytes；A/B/C/D 全 pin 隐式/
     显式、字面 Unicode/space/+/%2B/`%`/相邻 sibling/一次编码、scan S/S-1、
     leading zeros、byte cap exact-fit/少1/空 partial/组合、只读指纹。
  2. `retained_http_directory_history_strict_query_pins_head_routes_and_deadline`：
     严格四参数 whitelist/duplicate/encoded variants/malformed percent/UTF8/
     path/budgets 全 400 与 default 对拍；pin 缺失/空/trim空白 400、raw
     padded/wrong/nonresident 409 先于 path/budget/root/Git；HEAD 405 Allow GET
     空 body 零执行/零 queue（含 malformed/饱和/非 Git root）、与同构造器
     file-history HEAD 200 GET-fallback 对照；POST 等 405；zero search deadline
     下 directory history 字节不变而 search 504；新 24 route 精确挂载、前 23
     可达、旧 40 构造器本路由 404、未挂载路径 404。
  3. `retained_http_directory_history_error_mappings_root_git_state_and_shallow`：
     明确标注合成 manifest/文件系统/metadata 变异与真实 Git 证据区分：dirty/
     legacy/invalid recorded commit -> `snapshot_revision_unavailable`、缺失
     recorded commit object/缺父 commit/缺 recorded tree -> `history_object_missing`、
     plain nonGit snapshot -> `snapshot_revision_unavailable`、固定 root
     missing/nonGit/另一 repo（无 fallback）、partialClone/promisor -> 409；
     真实 Git plumbing symlink 120000/gitlink 160000 tree entry + 合成 manifest
     recorded commit 指向 → 404 `not_found`（不误判 dir）；真实浅仓 200 partial
     shallow-only 与 scan+shallow 组合，default exact parity。
  4. `retained_http_directory_history_queue_timeout_queued_rst_no_idle_and_head_405`：
     单 worker/单 queue 真实 TCP：pre-admission strict/blank/nonresident 错误零
     排队零执行；resident 非法 path/budget 排队后与 default 逐字节 parity（执行
     +1）；固定 A 排队期间 default A→B 仍返回 A oracle/bytes；saturation 503
     busy retry-after 1；HEAD 即使饱和也 405 zero queue/admission/execution；
     checkout no-idle 503 且 B 可读、释放恢复；queued zero-linger RST 不增加
     execution；zero search deadline + 150ms queue timeout 503 busy（非 504）、
     释放后 400/恢复；非驻留 C 409；history_sessions 0、只读指纹不变。
  5. `retained_http_directory_history_body_gate_head_405_direct_drop_rst_and_failure_release`：
     确定性 middleware 卡住响应首帧：admission idle、default A→B 后 B 可读、
     A release PoolStillReferenced、C pin CapacityExceeded；held 期间 HEAD 仍
     405 Allow GET 空 body/零执行且 A lease 仍持有；normal drain 字节一致后
     release A、加载 C；direct Router 未 poll Response drop 才释放 A；zero-linger
     RST 命中 body gate 后才释放 A；root/Git 失败（missing non-Git root 与有效
     另一 repo 缺 recorded commit）GET 409 typed 真实执行、HEAD 405 零执行，
     回收后 release A 成功，无 lease/admission/session 泄漏；history_sessions 0、
     只读指纹不变。
  6. `retained_http_directory_history_literal_wildcard_paths_posix`：
     POSIX-only 真实 Git 目录名含字面 `*`/`?`/`[1]` 与相邻 `starXdir`/`qQdir`
     对照（Windows 文件系统拒绝此类字符，测试在该平台直接返回；Linux/macOS CI
     执行）：真实 TCP retained/default exact JSON/bytes 与 raw Git oracle 对拍，
     证明 literal path 不按 glob/regex/前缀匹配。
- 未声称默认启用/生产热切换/部署/公开监听/自动 GC/其他路由或改变 #194/#221/
  #234 行为；仅显式 opt-in retained 第 24 条 `GET /api/v1/directory/history`
  adapter，不代表 #34 整体完成。

复现：

```bash
cargo test --locked -p xref-server --test retained_http_directory_history -- --test-threads=1
cargo test --locked -p xref-server --test directory_history -- --nocapture
cargo test --locked -p xref-server --test retained_http_file_history -- --test-threads=1
cargo test --locked -p xref-server --test retained_http_file_history_pages -- --test-threads=1
cargo test --locked -p xref-server --test directory_history_pages -- --test-threads=1
cargo test --locked -p xref-server --test retained_service_ownership -- --nocapture
cargo test --locked -p xref-server --test api_v1 -- --nocapture
cargo test --locked -p xref-cli --test directory_history_serve -- --nocapture
cargo test --locked -p xref-cli --test directory_history_pages_serve -- --nocapture
cargo test --locked -p xref-index --test git_directory_history -- --nocapture
```
