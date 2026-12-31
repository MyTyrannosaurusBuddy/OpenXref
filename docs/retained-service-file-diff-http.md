# Opt-in retained 固定双代单文件文本 diff HTTP 适配（#240 / #34）

`crates/xref-server/src/retained_http.rs` 在 #236 的二十四条 retained 读路由
基础上新增显式库构造器对，挂载既有固定双代单文件文本 diff 路由
`GET /api/v1/file/diff`（#80/#81/#223，docs/api-v1 §4.4）作为第 25 条：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router(Arc<RetainedService>, old_generation: &str, new_generation: &str) -> Result<Router, RetainedServiceError>`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；固定 diff 与
  其余无 deadline 路由不受该 deadline 影响）。
- `..._file_diff_router_with_deadline(Arc<RetainedService>, old_generation: &str, new_generation: &str, Duration) -> Result<Router, RetainedServiceError>`：
  同一二十五条路由，显式配置 search 执行期 deadline（对照/零 deadline 注入）；
  固定 diff 无请求级 budget/timeout 参数，始终使用
  `FileDiffOptions::default()`（context 3 / max_output_bytes 262144 /
  max_lines 2000 / timeout_ms 5000）。

旧四十个构造器（#191 至 #234 的默认/显式 deadline 构造器）和 #236 的两个
构造器（共 42 个）保持原路径集不变（`/api/v1/file/diff` 仍 404）；前 24 条
路由集保持。不改变默认 `serve()`、`AppState`、默认 Router、standalone 固定
`--file-diff-old-snapshot` 语义、未启用时默认 404、CLI/MCP/Web、
OpenAPI/schema、索引格式、既有 docs、管理/GC/部署；不提供公共热切换/GC/
部署，不做 pair discovery，不读 `CURRENT`/live HEAD/worktree，不 cold-load
或自动切代，不提供外部路径/root/commit/revision 参数，无 fetch/写操作/
checkout；不是通用 diff 服务。

## 构造器配置校验（fail closed）

两个构造器都只把**运维在构造时固定、有序的 old/new generation ID** 写入
不可变 router state，不捕获 pool、不加载代、不访问 registry 或 admission。
配置非法时在构造阶段直接返回
`RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { generation, reason })`，
`reason` 明确包含 `configured file diff old_snapshot_id` 或
`configured file diff new_snapshot_id`：

- 非空；不做 trim；不得含空白/控制字符；
- 不得为保留名 `CURRENT`；
- 必须通过 `xref_index::segments::is_safe_component`（非 `.`/`..`、无 `/`、
  `\`、`:`、NUL 等，单个安全相对组件），与既有 `PoolRegistry` generation pin
  校验一致。

语法合法但当前非驻留的 generation ID 允许构造（仅保存 ID），请求时按 #238
`prepare_pair_request` 的 `PinNotResident` 返回 typed 409 `snapshot_mismatch`
（`error` 含 `not resident`），不 cold-load、不回退 default/CURRENT。B/B 合法：
同一 backing pool/同一 required #57 reader lease，不重复 lease，不自动交换。

## 请求校验/执行顺序

handler `retained_v1_file_diff` 与 standalone `v1_file_diff_in` 共享同一
`validate_file_diff_query_parameters`、`validate_file_diff_against_pair`、
`check_file_diff_serving_snapshot`、`file_diff_payload_from_manifests` 和
`FileDiffOptions::default()`：

1. `ApiQuery<V1FileDiff>` 一次 form/percent 解码，`RawQuery` 交给既有 strict
   三参数 validator：仅接受 `old_snapshot_id`、`new_snapshot_id`、`path`；
   未知键（含 `limit`/`cursor`/`root`/`commit`/budget/timeout/percent-encoded
   变体）、重复 decoded key（含编码变体）、malformed percent/invalid UTF-8
   key 或 value 均 400 `bad_request`。一次解码（`+`→空格、字面 `+` 需
   `%2B`、`%25`→`%`、`%2525`→`%25`），不写回、不二次解码。
2. required `old_snapshot_id`/`new_snapshot_id`（Rust `trim()` 仅判空白，空白/
   缺失 400；非空 raw pin 保持字面不 trim）→ required 非空 `path`（缺失/空
   400；不 trim）。
3. configured pair 校验：恰好为反向 swapped pair 时 409
   `snapshot_mismatch`（`error` 含 `swapped`）；其它不一致为 409
   `snapshot_mismatch`（`error` 含 `must exactly match`）；方向原样保留。
   请求不能改变 pair。
4. 仅在以上校验全部通过后才进入 #238 `RetainedService::file_diff_pair_json`：
   `prepare_pair_request` 在 admission 前顺序捕获 old/new 两端 resident
   ownership + 已加载不可变 manifests；任何一端非驻留/已释放 → typed 409
   `snapshot_mismatch`，不进入队列/不建池/不装 lease 残留；错误在请求 root/path
   规范/Git 之前。
5. 复用 #238 bounded admission 与 worker：排队满 → 503 `busy`
   `retry-after: 1`；排队超时 → 503 `busy` `retry-after: 1`；queued future
   drop/RST 计入 queue cancelled 并释放 caller 持有的两端 owner；worker 持有
   两端 owner，只对 **new** pool 做一次 SQLite checkout（old 不 checkout；old
   被其他操作占用不影响 diff）；new 无空闲连接 → 503 `busy`
   `retry-after: 1`（`error` 含 `no idle SQLite connection`），零 closure
   执行；取消/完成后按 #238 固定顺序归还 checkout、两端 owner、permit。
6. worker 入口按 #238 校验 serving snapshot 等于 captured new snapshot ID
   （不符 typed `GenerationSnapshotMismatch`），closure 复用共享
   `check_file_diff_serving_snapshot`，再以 `RetainedService.repo_root` 固定
   授权 root 与两端 captured manifests 调用共享
   `file_diff_payload_from_manifests`；不读 CURRENT/HEAD/worktree，不重读磁盘
   manifest，不改变 repo/git 状态。
7. 成功响应体在双端 owner 仍存活时序列化，并由
   `RetainedPairJsonStream` 在 body 中继续持有整个 `RetainedPairResponse`；
   old/new 两端 owner 保持到 normal drain、HEAD 空 body 剥离、direct
   unpolled Response drop、client zero-linger RST 或错误路径才释放。不会在
   worker 退出或 JSON 序列化结束就提前释放 old owner。

## 200 契约

完全复用 #223 闭集 20 字段：`old_snapshot_id, new_snapshot_id, path,
old_commit, new_commit, old_blob, new_blob, same_blob, context_lines,
max_output_bytes, max_lines, timeout_ms, hunks, output_bytes, line_count,
complete, truncated, shallow, diff_note, incomplete_reasons`；每个 hunk 恰
6 字段 `old_start, old_lines, new_start, new_lines, header, lines`，每行恰
4 字段 `kind, old_line, new_line, text`（`kind` 为
`context`/`deletion`/`addition`/`no_newline`）。请求指定 pair 的 snapshot ID
原样回报；`old_commit/new_commit` 来自两端 captured manifest clean
`source_revision`；`same_blob=true` 时空 hunks（B/B 与跨 commit 同 blob 均
适用）；真实浅仓返回 200 `shallow=true`/`complete=false`/
`incomplete_reasons` 含 `shallow_repository`（same_blob 也非假完整）；固定
2000 行/262144 输出字节 cap 返回真实 partial（`truncated=true`/
`complete=false`/对应 reason）；不支持新增/删除/rename/二进制/模式变更。

## 错误 mapping / HEAD / 方法

worker 返回的 `ApiError` 经既有 `RetainedServiceError::Query` 转
`query_error_response`，与 standalone 对应错误保持状态/code/message 字节一致：

- 请求/path/query 校验 → 400 `bad_request`；
- dirty/legacy（缺 `source_revision`）/未知/非 Git snapshot revision →
  409 `snapshot_revision_unavailable`；
- 固定 root/repo 状态错误（如另一 repo、非 Git root、dirty/legacy、unsafe
  effective diff config）→ 对应既有 409
  `file_diff_repository_identity_mismatch` / `history_repository_unavailable` /
  `history_repository_unsupported` / `snapshot_revision_unavailable` 等；
- 新增/删除/缺失两端/仅 mode 变化/文件↔symlink 类型变化 →
  409 `file_diff_unsupported_change`；NUL 二进制 blob → 409
  `file_diff_non_text_blob`；输入 blob 超出固定上限 → 409
  `file_diff_input_too_large`；
- 缺失本地 Git 对象 → 409 `history_object_missing`；
- 仅 `busy` 可重试（503 + `retry-after: 1`）；内部错误 sanitized。

HEAD 保留既有 GET fallback：`GET /api/v1/file/diff` 路由未挂显式 `.head()`，
HEAD 真实执行 handler（含 query 校验、pair capture、admission、Git diff
渲染），返回与 GET 相同 status/Content-Type/Length 但空 body；错误时同样
GET fallback 空 body。其它方法（POST/PUT/DELETE/PATCH/OPTIONS）405，
`Allow: GET,HEAD`（与 #236 directory history 的显式 405 不同，本路由按票
保留既有 GET fallback）。

## 真实测试

新增 `crates/xref-server/tests/retained_http_file_diff.rs`（5 项，真实本地
Git，禁止远程）：

1. `retained_file_diff_real_git_oracles_standalone_parity_b_b_literals_routes_and_readonly`：
   真实 clean Git A/B/C 两个固定代（不同 blob、多 hunk、no-newline、empty
   file、中文+空格/`+`/`%2B`/`%` 相邻字面路径；C 后 live HEAD E 与 dirty/
   untracked worktree、`CURRENT`=C）固定 pair A→B；独立 raw `cat-file blob`
   检查 + 独立固定参数 `git diff --no-ext-diff --no-textconv --no-color
   --no-renames --src-prefix=a/ --dst-prefix=b/ -U3 --diff-algorithm=myers
   old new -- literal-path` parser oracle 对拍；同 configured pair standalone
   HTTP exact JSON/header/bytes parity；零 search deadline 不改变 diff 字节；
   字面 Unicode/`+`/`%2B`/`%` 一次编码；独立反向 B→A 仅由新构造器显式配置，
   请求不能 swap/改变；B/B cap=1 单 worker 单 pool/lease/checkout 不死锁；
   新 25-route 精确集合、旧 42 构造器本路由 404、未挂载路径 404；真实
   Git/index/CURRENT/只读指纹前后不变。
2. `retained_file_diff_config_strict_query_precedence_nonresident_head_and_parity`：
   非法配置构造器 fail closed（空/空白/控制字符/CURRENT/`.`/`..`/分隔符/
   含冒号/NUL/前后空白，old/new 两角色、default/with-deadline），错误角色化
   且零 service/admission/registry 变化；语法合法非驻留 ID 构造成功、请求
   409 不冷加载；严格三参数 whitelist/duplicate/encoded variants/malformed
   percent/UTF-8 400；已知编码键一次解码 exact parity；blank pin 400、非空
   字面 padded pin 409；顺序负控（swapped+缺/空 path 400、swapped+非空
   `../x` 409、正确 pair+`../x` 400、同 pair 错误消息/字节与 standalone
   parity）、4096/4097 UTF-8 路径边界；default CAS A↔B 与请求无关；两端
   非驻留 409 与无残留 lease；HEAD GET fallback 同 status/Content-Type/
   Length 空 body 且真实执行、HEAD 错误 fallback；其它方法 405 与 standalone
   `Allow` 一致；请求后 move CURRENT/live HEAD 到 C 并 dirty 仍字节不变。
3. `retained_file_diff_error_mappings_shallow_line_byte_caps_and_mode_symlink`：
   add/delete/missing-both/binary 409 与 standalone 字节 parity；固定 root
   另一 repo → `file_diff_repository_identity_mismatch`；仅 mode 变化及
   POSIX real symlink 类型变化 → `file_diff_unsupported_change`（Windows 本地
   无 symlink 权限分支在 Linux/macOS CI 执行真实 symlink 覆盖）；dirty/
   legacy manifest/非 Git → `snapshot_revision_unavailable`；缺失 Git blob
   → `history_object_missing` 且 Git 指纹不变；无效 effective diff 配置
   （`diff.context`/`core.autocrlf`）→ `history_repository_unsupported` 并恢复
   后 200；真实 Git 浅仓标记下 A/B diff 与 `same_blob` 均 200 partial
   `shallow_repository`；真实 2000 行与 262144 字节 cap partial 及独立
   library/standalone 对拍。
4. `retained_file_diff_queue_rst_no_idle_old_busy_default_switch_and_cleanup`：
   真实 TCP 单 worker/单 queue：worker 被占时 pre-admission 400/409 零 queue/
   execution；old resident checkout 被占用不影响 new-only diff（200 同字节）；
   new 无空闲连接 → 503 `busy` `retry-after: 1` 且 never-started +1、释放恢复；
   queue saturation 与 queue timeout 均 503 busy Retry-After 1、零 execution；
   排队期间 default B→A 切换后仍执行已捕获 A/B；queued zero-linger RST
   取消等待释放两端 owner、不增加 execution，随后 A/C 可正常 release/re-pin。
5. `retained_file_diff_body_gate_holds_both_owners_head_flip_and_cleanup`：
   确定性 middleware 卡住响应首帧期间 admission idle；default 交换后分别
   证明 A/B 非默认 `PoolStillReferenced`、C cap 仍 `CapacityExceeded`、B 单代
   文件读仍可用；HEAD 真实执行且 B lease 仍被 held body 持有；normal drain
   字节一致后 B 可 release、C 可 load；direct Router 未 poll Response drop
   才释放 A；zero-linger RST 命中 body gate 后仅释放两端 owner 并可回收；
   错误 cleanup（path 400、unsupported change 409）后两端 owner/admission
   全释放、B 可 release、C 可 load；全程 index/Git/CURRENT 指纹只读不变。

未声称默认启用/生产热切换/部署/公开监听/自动 GC/其他路由或改变 #223
standalone 行为；仅显式 opt-in retained 第 25 条 `GET /api/v1/file/diff`
adapter，不代表 #34 整体完成。

复现：

```bash
cargo test --locked -p xref-server --test retained_http_file_diff -- --test-threads=1
cargo test --locked -p xref-server --test file_diff -- --nocapture
cargo test --locked -p xref-server --test file_diff_query_encoding -- --nocapture
cargo test --locked -p xref-server --test api_v1 -- --nocapture
cargo test --locked -p xref-server --test retained_service_pair_ownership -- --nocapture
cargo test --locked -p xref-server --test retained_service_ownership -- --nocapture
cargo test --locked -p xref-server --test retained_http_file_history -- --test-threads=1
cargo test --locked -p xref-server --test retained_http_directory_history -- --test-threads=1
python tools/test_api_v1_schema.py -v
```
