# Opt-in retained 固定代单文件近期历史 HTTP 适配（#234 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在 #232 的二十二条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、`GET /api/v1/file/history/pages`、
`GET /api/v1/refs`、`GET /api/v1/file/blame`、`GET /api/v1/search`、
`GET /api/v1/symbols`、`GET /api/v1/files`、`GET /api/v1/tree`、
`GET /api/v1/include`、`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`、`GET /api/v1/tree/descendants`、
`GET /api/v1/file/find`、`GET /api/v1/files/prefix`、
`GET /api/v1/files/basename`、`GET /api/v1/files/basename-prefix`、
`GET /api/v1/symbols/name-prefix`、`GET /api/v1/symbols/location`、
`GET /api/v1/symbols/name-substring`、`GET /api/v1/symbols/name-qualified`）
之外，挂载既有单文件近期历史路由 `GET /api/v1/file/history`
（#70/#167/#220，docs/api-v1 §4.2）：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；file/history
  与其余无 deadline 路由不受该 deadline 影响）。
- `..._file_history_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一二十三条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；file/history 无搜索期限。

既有三十八构造器（#191 至 #232 的默认/显式 deadline 构造器）保持原路径集
不变（`file/history` 仍 404），默认/显式 search deadline 语义兼容；不改变
默认 `serve()`、`AppState`、默认 Router、`V1FileHistory`/`ApiQuery` 提取器、
`v1_file_history_in`、`history_with_validated_root`、
`recent_file_history_for_snapshot`、typed history error mapping、
#194/#221 分页历史 session、CLI/MCP/Web、OpenAPI/schema、索引格式、管理/GC/
部署，也不新增旧 22 条路由语义或扩大固定授权。

- **固定授权 repo_root**：`RetainedService::new` 已要求非空固定 `repo_root`；
  本构造器复用 `RetainedService.repo_root`，在 admission 前捕获 prepared
  generation pool ownership，并在 worker 内调用既有
  `v1_file_history_in(searcher, p, Some(repo_root))`；无请求参数可改
  root/repo/commit（未知扩展参数按现有 `ApiQuery` 忽略），不回退 manifest
  root/CURRENT/HEAD/cwd/工作树/另一快照。handler 不运行 fetch/写操作，只用
  既有只读取证 Git plumbing；不做 lazy fetch。
- **既有 #220 query 语义（非 strict whitelist）**：`V1FileHistory` 仅
  `path`（必填 String）、`snapshot_id`（Option）、`limit`（默认 20，1..=100）、
  `max_commits_scanned`（默认 256，1..=4096）、`max_output_bytes`（默认
  262144，1..=1048576）。未知参数忽略（不能改变授权 root/recorded
  revision）；重复/非法数字与 malformed encoding 完全复用 `ApiQuery` 现有
  serde/form 一次解码行为（不是 strict whitelist）。
- **pin**：`snapshot_id` 缺失、空或仅 Rust `trim()` 空白（空格/tab 等）为
  400 `bad_request`；任何非空 raw pin（含前后空白/padded/换行）保持字面不
  trim，按 `Pinned` 在 admission 前匹配 resident generation，错/旧/非驻留
  409 `snapshot_mismatch`（保留 typed envelope，无 Default/CURRENT fallback/
  冷加载）。在 extractor 成功解析后，pin 判定先于 root/options/path/Git
  validation；extractor 解析失败（如缺 `path`、非数字 limit）先返回
  400（不假造早于 extractor 的 pin 判定）。
- **path/options**：`path` 为字面 normalized repo-relative 路径，UTF-8
  <=4096 bytes、非空、无 NUL/控制字符、无 `\`、不以 `/` 开头、各 `/` 段
  非空且不为 `.`/`..`；空格/`+`/`%`/中文/emoji 等按一次 form 解码字面
  使用，不 trim/归一化/改大小写。`limit`/`max_commits_scanned`/
  `max_output_bytes` 超出范围由既有 `FileHistoryOptions::validate` 判 400
  `bad_request`，不 clamp。
- **HEAD 保持 GET fallback**：本路由用 axum `get(...)`（不挂显式 405
  handler），HEAD 返回与 GET 相同 status/`Content-Type`/`Content-Length`、
  空 body，实际执行固定代 worker handler、admission 与 ownership/release
  （不声称零 query/405）；POST/PUT/DELETE/PATCH/OPTIONS 为 405。错误
  （400/404/409/500）HEAD 也保持相同状态/headers 与空 body；root/Git
  失败不泄漏 lease/admission/history session。
- **成功 200 闭集 15 字段**：`snapshot_id`、`recorded_commit`、`path`、
  `limit`、`max_commits_scanned`、`max_output_bytes`、`entries`、
  `commits_scanned`、`output_bytes`、`complete`、`truncated`、`shallow`、
  `renames_followed=false`、`rename_boundary_note`、`incomplete_reasons`；
  每个 entry 恰好 7 字段 `commit`、`parents`、`author_name`、
  `author_email`、`author_time`、`committer_time`、`subject`，JSON bytes /
  cap / partial / shallow / compact entry 完全复用 #220；不改为
  first-parent-only、不 follow rename、不暴露 diff/blame/work/total/cursor。
  记录 commit 来自 pinned generation manifest 的 clean `source_revision`；
  ancestry 使用 all-parents `rev-list`，`diff-tree -m` 对 merge 检查相对
  任一父的变化；同路径 delete+recreate 分别计入触碰；rename 边界按字面
  path，不跟随旧名。`limit`/`max_commits_scanned`/`max_output_bytes` 与
  `output_bytes`（按 entry compact JSON 字节计）产生既有 `truncated`/
  `complete`/`incomplete_reasons`（`limit_reached`、
  `commit_scan_limit_reached`、`output_byte_limit_reached`、
  `shallow_repository`）及精确 `commits_scanned`。
- **错误分流**：unknown/dirty/legacy/non-Git/invalid recorded commit ->
  409 `snapshot_revision_unavailable`；无固定授权 root/非 Git root ->
  409 `history_repository_unavailable`；partial/promisor unsupported ->
  409 `history_repository_unsupported`；missing local commit/tree object ->
  409 `history_object_missing`；recorded commit 缺 tracked path/non-blob ->
  404 `not_found`（与 partial 200 严格区分）；invalid limit/scan/output/path ->
  400 `bad_request`；Git version unsupported -> 500
  `history_git_unsupported`；MalformedCommit/GitCommand -> 500 sanitized
  `internal`；错误正文保持闭集 `{error,code,retryable}`，不伪造不可达错误。
- **真实测试与范围**：`crates/xref-server/tests/retained_http_file_history.rs`
  （5 项，真实本地 Git 2.53.0.windows.2 记录于测试日志，禁止远程）：
  1. `retained_http_file_history_real_git_abcd_merge_oracle_parity_pins_caps_and_encoded_paths`：
     真实 clean Git A/B1/B2/side/merge C/D1-D3 的 A/B/C/D fixed generations
     + dirty 工作树与 CURRENT tombstone；独立 raw `git rev-list`（all
     parents）、`diff-tree -m`、`ls-tree -z`、`cat-file commit` oracle 对拍
     retained 与 same-pin default HTTP exact JSON/bytes；覆盖 merge 相对
     second parent 变化仍计入、无关 B1/side 提交被跳过但 commits_scanned
     计数、rename boundary（new_name 仅 D3、old_name 404）、delete+recreate、
     CRLF/UTF-8/中文/emoji/字面空格+%路径一次编码、non-monotonic times、
     normalized path/option errors、unknown root/repo/commit 扩展忽略、
     repeated params parity、limit K/K+1、scan cap exact/off-by-one/empty
     partial/scan-cap-over-limit precedence、output byte cap exact/off-by-one/
     empty partial/combined caps、`commits_scanned`/`output_bytes` 精确计数、
     readonly CURRENT/repo/index/generation 指纹与 history_sessions 0。
  2. `retained_http_file_history_query_head_constructors_routes_and_deadline`：
     query extractor 非 strict 行为 parity、错误 path/limit parity、pin
     缺失/空/空白 400 与 padded/wrong/current/newline 409、extractor 失败
     先于 pin 与 pin 先于 options/path、HEAD GET-fallback（status/
     Content-Type/Content-Length 相同、空 body、真实 handler 执行统计）、
     POST 等 405、zero search deadline 不影响 history 而 search 500ms 仍 504、
     旧 38 构造器 file/history 404、新 23 路由精确挂载、前 22 路由回归检查。
  3. `retained_http_file_history_error_mappings_root_git_state_and_shallow`：
     明确标注为合成不可加载 manifest/文件系统变异的 dirty/legacy/invalid
     recorded commit（snapshot_revision_unavailable vs missing object）、
     plain non-Git snapshot、fixed root mismatch/non-Git/missing/另一 repo
     （无 fallback）、partialClone/promisor unsupported、missing parent commit/
     tree object history_object_missing、absence tracked dir/missing/live-only
     404、real shallow repository 200 partial（shallow_repository 且不误称
     complete/truncated）与 raw Git oracle/同代 default 精确 parity。
  4. `retained_http_file_history_queue_timeout_queued_rst_no_idle_and_head_admission`：
     单 worker/单 queue slot 真实 TCP：pre-admission 错 pin/extractor 400/409
     零排队零执行；resident 非法 limit/path/options 排队后 400 且与 default
     逐字节 parity（执行+1）；固定 A 排队期间 default A→B 仍返回 A
     oracle/bytes；saturation 503 busy retry-after 1；checkout no-idle 503
     且 B 可读、释放恢复；queued zero-linger RST 取消不增加 execution；
     HEAD 实际进入 queue/admission/handler 后返回空 body 与 GET length；
     zero search deadline + 150ms queue timeout 503 busy（非 504），释放后
     返回 400/恢复；非驻留 C 409；history_sessions 0、只读指纹不变。
  5. `retained_http_file_history_body_gate_head_direct_drop_rst_and_failure_lease_release`：
     确定性 middleware 卡住响应首帧：admission idle、default A→B 后 B 可读、
     A release PoolStillReferenced、C pin CapacityExceeded；held 期间 HEAD
     405 不存在而是实际 GET-fallback 200 空 body/同 Content-Length、仍持 A
     lease；normal drain 字节一致后 release A、加载 C；direct Router 未 poll
     Response drop 才释放 A；zero-linger RST 命中 body gate 后才释放 A；
     root/Git 失败（missing non-Git root 与有效另一 repo 缺 recorded commit
     对象）GET/HEAD 均 409 typed 且真实执行、admission idle 后 release A
     成功，无 lease/session 泄漏；history_sessions 0、只读指纹不变。
- 未声称生产热切换/部署/公开监听路径/自动 GC/大库全量历史/其他新路由或改变
  #194/#221 分页行为；合成 manifest/文件系统 metadata 变异明确标注非 Git
  证据；仅显式 opt-in retained 第 23 条 `GET /api/v1/file/history` adapter。

复现：

```bash
cargo test --locked -p xref-server --test retained_http_file_history -- --test-threads=1
cargo test --locked -p xref-server --test file_history -- --nocapture
cargo test --locked -p xref-server --test retained_http_file_history_pages -- --test-threads=1
cargo test --locked -p xref-server --test retained_generation -- --nocapture
cargo test --locked -p xref-cli --test file_history_serve -- --nocapture
```
