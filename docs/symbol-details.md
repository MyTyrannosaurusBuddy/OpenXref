# 固定快照选定符号 details 与有界多地点证据（#284）

本切片只新增 `xref-index` 库层只读查询：从固定快照 `Searcher` 按精确
`snapshot_id` 和 `symbols.id` 主键读取一个已选择符号的持久化 metadata，并在
同一 pin 下按 `symbol_locations.id` 稳定顺序返回有界、逐条复核的原始地点
列表。它不是全量位置枚举、不做 origin filter、不解析名字推断语义、不读取
工作树、不跨代 / 不读 `CURRENT`、不改变既有 #104/#105 优先单 location API，
也不改 HTTP/Web/MCP/context/CLI/route/schema/`INDEX_FORMAT`（仍为 22）/
图数据库/导入流程/授权。

## API

```rust
use xref_index::search::Searcher;
use xref_index::symbol_details::{
    SymbolDetailsOptions, SymbolDetailsQueryError, SymbolLocationsStatus,
};

let details = searcher.symbol_details(
    &snapshot_id,       // 必填显式 pin，必须精确等于已加载快照
    symbol_id,          // 精确 symbols 主键 handle
    SymbolDetailsOptions {
        location_limit: 20,                    // 默认 20，硬上限 100
        max_output_bytes: 256 * 1024,          // 默认/硬上限 256 KiB
        max_source_read_bytes: 8 * 1024 * 1024,// 默认 8 MiB，硬上限 64 MiB
    },
)?;

// 可选：接入共享只读预算 hook（仅对实际新建的每文件 line-start 索引扫描计费）
let details = searcher.symbol_details_with_budget(
    &snapshot_id,
    symbol_id,
    SymbolDetailsOptions::default(),
    Some(&mut shared_budget),
)?;
```

`SymbolDetailsOptions::default()` 等于 `location_limit=20`、
`max_output_bytes=262144`、`max_source_read_bytes=8388608`。所有输入严格
校验、不 clamp：

| 字段 | 默认/硬上限 | 允许范围 | 非法错误 |
| --- | --- | --- | --- |
| `location_limit` | `DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT=20` / `MAX_SYMBOL_DETAILS_LOCATION_LIMIT=100` | 1..=100 | `InvalidLocationLimit { value, max }` |
| `max_output_bytes` | `DEFAULT_SYMBOL_DETAILS_OUTPUT_BYTES=MAX_SYMBOL_DETAILS_OUTPUT_BYTES=262144` | 1..=262144 | `InvalidMaxOutputBytes { value, max }` |
| `max_source_read_bytes` | `DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES=8388608` / `MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES=67108864` | 1..=67108864 | `InvalidMaxSourceReadBytes { value, max }` |

校验顺序：`Searcher` 先比较显式 pin（错/空 pin 为 typed
`SnapshotMismatch { requested, loaded }`，不读其他代/CURRENT，且优先于其他
错误）→ options 校验 → `symbols` 主键查找。未知 `symbol_id`（包括负数/0/
`i64::MAX`）返回 typed `UnknownSymbol { snapshot_id, symbol_id }`。已知
external/placeholder 行是成功的 `SymbolDetails`（`locations=[]`、
`locations_status=NoStoredLocations`、`partial=None`），与未知 handle 明确
区分。已知符号在 metadata-only 投影本身超过 `max_output_bytes` 时返回 typed
`OutputByteBudgetTooSmall { required_bytes, limit }`；其他 SQLite 错误包装为
`Storage { message }`；共享 hook 拒绝/超期为 transparent
`Budget(SearchReadBudgetError)`。

## Symbol metadata 语义（symbols 行持久化值）

`SymbolDetails` 的 metadata 字段全部按主键从本代 `symbols` 行直接读出，
不按 name/alias 猜、不合并其他 snapshot 或其他 symbol 行：

- `snapshot_id`、`symbol_id`；
- `scheme`、`key`、`raw_symbol`（可空）、`lang`、`name`、`kind`、
  `container`（可空）；
- `signature`、`params`、`scope`（均可空，缺失即 `None`/JSON `null`）；
- `origin`、`confidence`、`is_local`、`internal_linkage`。

边界声明：

- 这些是**该 `symbols` 行实际持久化的 metadata**。`origin`/`confidence` 是
  该 symbol 行的值（例如 L1 symbol 行可为 `tree-sitter`/`heuristic`，而它
  的 location 行 origin 可为 `l1`；共享 SCIP symbol 行保留首次写入/
  materialize 的 origin/confidence，而其 location 行逐条带各自导入 origin/
  confidence）。它们不是“所有 producer 独立签名”，也不是任何特定 location
  的 origin/confidence；逐条 location 证据见 `locations[]` 自己的
  `origin`/`confidence`。
- schema 没有持久化的 documentation/注释等字段，本接口不返回也不新造文档；
  `signature`/`params`/`scope` 未保存时诚实为 `None`，不解析名字、不扫源文件
  为符号拼造签名，不做类型/调用/静态数据流推断。
- `SymbolLocationsStatus` 三态：`NoStoredLocations`（SQL 候选探查 0 行，
  已知 handle 如 external/占位或确实无位置行）、`NoReadableLocation`（有
  候选行被看到/预算停止，但没有可返回的有效 location；必须结合
  `partial`/`work` 判断 invalid/unread/预算原因，**不表示全图无定义**）、
  `Located`（至少返回一条有效 location，列表仍可能 partial）。

## 同 pin 有界原始地点列表

`locations: Vec<SymbolDetailsLocation>` 每项包含：

- 真实 `location_id`、经快照校验的 `file_id` 与固定 snapshot 相对 `path`；
- 原始 `role`（`definition` / `declaration` 分开保留，其他 raw role 如
  `reference` 原样不改名）、原始 `origin`、原始 `confidence`；
- 原始 0-based UTF-8 半开字节区间 `start_byte`/`end_byte`；
- 原始存储的 1-based 行号与 **1-based byte column**：`line`/`col`/
  `end_line`/`end_col`（按字节计，CRLF 与 UTF-8 多字节/emoji 都不按 UTF-16
  重算或改写）。

关键契约：

- 严格按 `symbol_locations.id ASC` 稳定升序；不按 origin 过滤、不按 role
  合并/排序、不折叠同坐标不同 origin/role 的重复 raw 行。每条保留自己的
  `location_id`、`origin`、`confidence`、`role`。
- 每条候选复用的验证逻辑与 #104 完全相同（共享
  `symbol_location::validate_location_candidate`）：先检查非空无控制 role、
  i32→u32 范围、`start_byte < end_byte`、1-based 非零 line/col、同行
  `end_col > col`；再校验 `files` 行与已加载 SnapshotData `FileMeta` 的
  file id/path/hash/size/content_pack 完全一致、安全 repo-relative path
  （非空 ≤4096、无 NUL/control、非绝对/盘符/UNC/反斜杠/`.`/`..`/空 segment）、
  manifest root 存在时做词法 root containment（不访问工作树）、冻结内容
  pack 字节长度一致、UTF-8 边界、以及用每文件 line-start 索引（仅 `\n`
  换行，CRLF 的 `\r` 留在前一行）逐字节复核缓存 line/byte-col 与
  `start_byte`/`end_byte` 一致。未通过的行不返回，计入
  `invalid_location_rows_skipped`，不会用当前文件或未验证坐标造 location。
- 只读定义：只读取已加载快照 SQLite 与冻结 content pack；不读工作树/
  `CURRENT`/其他代，不修改索引/文件。

## SQL 与有界读取

恰好两条 SQL 语句（无其他扫描）：

- 符号 metadata：`SELECT id, scheme, key, raw_symbol, lang, name, kind,
  container, signature, params, scope, origin, confidence, is_local,
  internal_linkage FROM symbols WHERE id=?1`，计划
  `SEARCH symbols USING INTEGER PRIMARY KEY`。
- 地点列表：
  `SELECT l.id, l.file_id, l.role, l.start_byte, l.end_byte, l.line, l.col,
  l.end_line, l.end_col, l.origin, l.confidence, f.path, f.hash, f.size,
  f.content_pack FROM symbol_locations l LEFT JOIN files f ON f.id=l.file_id
  WHERE l.symbol_id=?1 ORDER BY l.id ASC LIMIT ?2`，计划
  `SEARCH l USING INDEX idx_symloc_symbol (symbol_id=?)` +
  `SEARCH f USING INTEGER PRIMARY KEY`，无 `SCAN`、无 `TEMP B-TREE`。
  `?2 = location_limit + 1`：逐行读取前 `location_limit` 行；若还存在第
  K+1 行只作为“有更多未读 raw 行”的 lookahead 存在性探针（不读取其列），
  设置 `has_more_location_rows=true` 并返回 `LocationLimit` partial。不
  materialize 全表、不按所有 symbol 扫、无 cursor/session/自动续页；这只是
  有界确定性列表，不宣称完整所有 locations。
- 无效/预算停止的语义：无效行会计数并继续（直到 K 行窗口/其他预算停止）；
  若全部 K 行读完且无 K+1 lookahead，但存在 invalid 行，返回
  `partial reason=InvalidLocationRows`（结果可同时含有效位置），绝不把无效
  行当成“完整无定义”。若 K+1 存在且同时有 invalid 行，主 `partial.reason`
  为 `LocationLimit`，invalid 计数仍保留在 `partial`/`work`。

## 预算、partial、typed 错误与精确输出 bytes 口径

- **Location 预算**：恰好 K 行且无第 K+1 行 → 完整；存在第 K+1 行 →
  `partial LocationLimit`，返回前 K 个有效行（可能少于 K，因为前 K 行含
  invalid），`location_rows_accessed=K`，`candidate_rows_read=K+1`，
  `has_more_location_rows=true`。总未读尾数未知（不做无界 `COUNT(*)`），
  只证明至少 1 行未读。
- **输出 bytes 预算**：`max_output_bytes` / `output_bytes` 测量**核心返回
  载荷**的 canonical compact JSON（无空白）UTF-8 字节数，包含字段：
  `snapshot_id, symbol_id, scheme, key, raw_symbol, lang, name, kind,
  container, signature, params, scope, origin, confidence, is_local,
  internal_linkage, locations[]`；每个 location 包含
  `location_id, file_id, path, role, origin, confidence, start_byte,
  end_byte, line, col, end_line, end_col`。**不包含** `locations_status`、
  `partial`、`work`、`output_bytes` 或 options 回显。字符串按 JSON 转义，
  Unicode 保持原始 UTF-8；`output_bytes` 等于实际 compact JSON 长度
  （模块单测与集成测试均用独立 `serde_json` 复算对拍）。
  - metadata-only 投影都放不下：typed `OutputByteBudgetTooSmall` error，
    不返回超预算载荷、不截断字符串。
  - metadata 放得下，但加入下一条有效 location 后超预算：返回已返回前缀 +
    `partial reason=OutputByteBudget`；整条 raw location 被拒绝，不截断
    path/role/origin/confidence 等字符串；若尚无 location 返回则
    `locations_status=NoReadableLocation`（仍不是“无定义”声明）。
    恰好等于预算为完整；少 1 字节按无法容纳的候选触发 partial/error。
  - 长 raw signature 合成测试：超过 256KiB 硬上限 metadata 返回 typed
    `OutputByteBudgetTooSmall { required_bytes>300000, limit=262144 }`；
    未超上限时原样返回完整 signature，不截断、不改写。
    长 raw location role（5000+ bytes）合成测试：预算不足时整条省略并
    partial，充足时完整返回原字符串。
- **pinned source/line-index 预算**：每个新文件首次验证需要建立 line-start
  索引时，先检查
  `line_index_bytes_scanned + pinned_file_len <= max_source_read_bytes`，超过
  则立即停止并返回 `partial reason=SourceReadBudget`；该候选已计入
  `location_rows_accessed`，但不计入 invalid、不返回、不扫描字节、不调用
  外部 hook。恰好等于上限可建；少 1 字节即拒绝新文件，但同文件后续行仍可
  复用已缓存索引（不会再收费）。同文件多行（含不同 origin/role）只建一个
  索引并只扫描/计费一次；不同文件按各自实际 pinned 字节数分别计费。
  `symbol_details_with_budget` 的 `SearchReadBudget` hook 只在内部预算允许
  且确实要扫描新文件时依次收到 `before_content_read(file_len)` /
  `after_content_read(file_len)`；共享 batch 拒绝时返回 typed
  `Budget(SearchReadBudgetError)`，不返回伪 partial。入口/每行前/结束时的
  `check_budget_deadline` 与 #104 一致。cheap 拒绝行（空 role/越界/缺 file
  行等）不建索引、不调用 hook、不计扫描字节；已经触发扫描但随后坐标矛盾的
  invalid 行仍按实际扫描计费。
- **partial 优先级**：先遇到预算停止时保留 `SourceReadBudget` 或
  `OutputByteBudget`；未提前停止且 K+1 行存在 → `LocationLimit`；否则
  invalid>0 → `InvalidLocationRows`；否则 `partial=None`。`partial` 与
  `work` 同时给出 `location_rows_accessed`、
  `invalid_location_rows_skipped`、`locations_returned`、
  `has_more_location_rows`，调用方可判断已读/无效/未读/预算停止情况。
  `has_more_location_rows` 只有在观察到 K+1 lookahead 时才是 true；提前因
  source/output 预算停止时为 false，表示未继续探查而不是“确定没有更多行”。

## 诚实 work 计数

`SymbolDetailsWork`：

- `algorithm="sqlite_symbol_details_locations_index"`；
- `symbol_rows_accessed=1`（成功找到符号）；
- `location_rows_accessed`：实际读取并尝试校验的候选行数（≤
  `location_limit`，含 invalid 行和预算停止行）；
- `candidate_rows_read = location_rows_accessed + usize::from(has_more_location_rows)`：
  实际从 `LIMIT K+1` 语句取出的行数（含 K+1 lookahead；提前预算停止时为
  已取行数）；
- `invalid_location_rows_skipped`：所有权/path/UTF-8/坐标校验拒绝行数；
- `locations_returned`：最终放入 `locations` 的有效行数；
- `has_more_location_rows`：K+1 lookahead 是否存在（未读尾数不估造）；
- `line_indexes_built` / `line_index_bytes_scanned`：实际建立的 distinct 文件
  line-start 索引数与实际扫描的 pinned 文件字节总数；
- `sqlite_vm_steps`：两条 SQL（symbols PK + locations LIMIT）实测
  `StatementStatus::VmStep` 之和；不包含额外扫描；
- `output_bytes`：与顶层 `output_bytes` 相同的 compact core JSON 字节数。

整次调用固定最多 2 条 SQL 语句；location 语句读取行数硬上界为
`min(location_limit+1, ...)` ≤ 101 行，line-index 扫描字节硬上界由
`max_source_read_bytes`（≤64MiB）限制，输出字节 ≤
`max_output_bytes`（≤256KiB），无按所有 symbol/全表 location 扫描。


## HTTP sibling（#286，默认只读 `GET /api/v1/symbols/details`）

#284 库入口已由 #286 作为默认只读 HTTP sibling 接通；库层 SQL/坐标/JSON core
projection 语义原样复用，不改本文件前文的 `Searcher::symbol_details`、
options、partial/work 或错误类型。HTTP 包装只做严格 query 校验、固定
Searcher pin 调用、`SymbolDetails` 完整字段序列化与 typed error 映射：

- **请求**：`GET /api/v1/symbols/details`，严格 query whitelist 仅
  `snapshot_id`（必填）、`symbol_id`（必填）、可选 `location_limit` /
  `max_output_bytes` / `max_source_read_bytes`。key/value 严格一次 form/
  percent decode + 有效 UTF-8，未知/重复/malformed 400；空/缺 snapshot 400，
  非空 raw pin 字节字面比较且不 trim/不回落（错/旧/空白/CURRENT pin 在
  symbol_id/options 前 409 `snapshot_mismatch`）；`symbol_id` 与 #105 完全同
  语义（严格 ASCII 正十进制 i64，前导零按数值解析，0/负/符号/小数/hex/
  科学计数/空白/NUL/非 ASCII/溢出 400）；三个 budget 缺省取库默认
  `20/262144/8388608`，硬上限 `100/262144/67108864`，`0`/符号/小数/空白/
  溢出/超上限 400 且不 clamp。
- **响应与 status/partial/work**：200 闭集 24 字段
  `docs/api/schemas/symbol-details-response.schema.json` 完整保留
  `SymbolDetails`（metadata、nullable `raw_symbol`/`container`/`signature`/
  `params`/`scope`、按 `location_id` 严格升序且不折叠的原始 `locations`、
  `locations_status`、nullable `partial`、`work`、精确 compact core
  `output_bytes` 与 options 回显）。`locations` 每项保留独立 `location_id`/
  `file_id`/`path`/`role`/`origin`/`confidence`/`start_byte`/`end_byte` 与
  原始 1-based `line`/`col`/`end_line`/`end_col`（UTF-8 byte column，非
  UTF-16）；`no_stored_locations`（external/空 handle）与
  `no_readable_location`（候选全 invalid/预算停止）为 200 且绝不称全部
  定义/声明，`unknown symbol_id` 为 item-free `404 not_found` envelope。
  `partial` 的 `location_limit`/`output_byte_budget`/`source_read_budget`/
  `invalid_location_rows` 分离并与 `work` 计数精确一致；`output_bytes`/
  `work.output_bytes` 只计 17 字段 compact core JSON 字节，**不是** HTTP
  wrapper/envelope 字节。语义 helper 同时校验 #284 可证的最小结构不变量：
  `line_indexes_built >= 返回 location 的 distinct file_id 数`、
  `line_index_bytes_scanned >= 每个返回 file_id 的最大 end_byte 之和`、
  built 不超过返回/invalid 可归属 file_id（`output_byte_budget` 停止行可
  +1）、`sqlite_vm_steps > 0`，以及 `location_limit`/`invalid_location_rows`/
  完整窗口 `returned + invalid == accessed`、预算停止恰好 1 条未归因行；
  这些不是 provenance 认证，真实来源由独立 raw SQLite/content pack/Git blob
  oracle 验证。
- **错误映射**：options/query 非法 → 400 `bad_request`；pin mismatch → 409
  `snapshot_mismatch`；unknown → 404 `not_found`；metadata-only 投影超过
  `max_output_bytes`（含长 raw signature）→ typed `500
  symbol_details_output_byte_budget_too_small`（不返回截断载荷）；库
  `Storage`/其他内部失败 → 脱敏 `500 internal`（无 SQL/本地路径/库错误
  原文）；admission 队列超时仍 `503 busy`（retryable=true + Retry-After）。
- **HEAD/capabilities/范围**：显式 HEAD 405 `Allow: GET` 空 body 零 query
  提取/DB 工作/副作用，其他非 GET 405。capabilities 仅增加
  `/api/v1/symbols/details` endpoint（#286 仅新增 endpoint 无新 feature/limit；
  当前默认 37/35/76，可选 mount 路由同时启用最多 40/38/76），不暴露 roots/mappings。不扩展
  retained/activation、不自动切换代、不读工作树/CURRENT，无 CLI/Web/MCP/
  context（#307 后新增 HTTP POST /api/v1/context `symbol_details` item，#308
  后在既有 MCP `openxref_context` 增加第八分支薄映射，见文末；Web 不变）、
  导入、索引格式/schema migration、graph/call
  推断或部署变更。
- **测试与验证**：新增 `crates/xref-server/tests/symbol_details.rs`（真实
  Git 固定 A/B commits `f6fef6912b21729f6dd0eef1e84066bfbd2e7c9f` /
  `a1a873174c3b96e3cf8b9ac68e19f35183d4e3e1` + L1/SCIP 两 origins +
  dirty C + raw SQLite/content pack/fixed Git blob 独立 oracle 对拍真实
  loopback TCP JSON + strict query/HEAD/POST/K=1/default/max/超 max/output
  bytes core 边界/source read budget 同文件 cache/invalid 与 malformed 行
  邻接合法行与全坏/metadata typed 500/storage sanitized/partial reasons
  分离/旧 #105 refs relationships capabilities 回归/只读 fingerprint）、
  `crates/xref-server/src/lib.rs` 的 error mapping 与共享 admission 测试，
  以及 `tools/test_api_v1_schema.py` 的 `check_symbol_details_data_semantics`、
  `SymbolDetailsContractHttpSchemaTest`、schema/OpenAPI/negative controls。
  复现命令见 `docs/api-v1.md` §8.5.1；本机 Windows 实跑与 Linux/macOS CI
  覆盖三平台。限制：仅固定快照单符号有界详情 HTTP/default 只读；不返回
  未持久化文档/推断图/调用，不做 origin filter/cursor/session/自动分页/
  跨代 fallback/retained/CLI/Web/MCP/context（#307 新增 HTTP context item，
  #308 新增 MCP context 第八分支薄映射），partial 结果不代表完整定义/声明集合；fixture 为公开临时 Git+SCIP
  夹具与合成注入边界，不含私有路径或生产语料。

## 测试与实跑

新增集成 `crates/xref-index/tests/symbol_details.rs`（4 项）+ 模块单测
`symbol_details::tests`（2 项）：

1. `symbol_details_two_origin_git_scip_oracle_metadata_locations_and_replace`：
   真实公开临时 Git（固定 commit
   `4975811d77db2806b434f8c56dfbc6f908536614`；固定身份/日期/分支与字节；
   持久 `core.autocrlf=false`、`core.safecrlf=false`、
   `core.precomposeunicode=false`、`core.ignorecase=false`、
   `core.quotepath=false`、`commit.gpgsign=false`；CRLF/Unicode/emoji 路径
   `src/中文 😀 空格.c`）+ 现有 `build_index` L1（C/C++/Java）与 `import_scip`
   A/B 两 origin（SCIP raw declaration/definition 同坐标重复、同名 local
   跨 origin 隔离、共享 global symbol 行多 origin 地点、external 占位
   endpoint、同 symbol 多 declaration+definition）构造真实
   C/C++/Java+SCIP 证据，并用 `git show <commit>:<path>` 固定 blob 字节与
   全部 fixture 文件（含 CRLF/emoji 路径）逐字节对拍。与独立 SQLite
   `symbols`/`symbol_locations` raw rows + manifest content pack + 独立
   逐字节 line/col oracle 对所有符号逐项对拍 identity/metadata 全部字段、
   location_id/file_id/path/role/origin/confidence/bytes/1-based byte
   line/col/顺序/状态。显式验证：L1 合并声明+定义 symbol 两个 role、L1 行
   origin `tree-sitter` 与 location origin `l1` 区分；C static
   `internal_linkage`、local `is_local`；C++/Java overload 同名不同 params
   精确 id 不合并；SCIP 共享 symbol 行 + 6 条按 id 顺序的 A/B/role 重复
   raw 行；local 0 A/B 不同 id；emoji/CRLF 字节列与 UTF-16 列不同；外部
   占位已知 handle 与 unknown typed error 区分；replace origin A 后新代
   只剩 B 3 行而旧 pin 代 6 行不漂移；错 pin 双向 typed mismatch；最后写脏
   工作树证明两个固定代地点列表不随 live 文件变化。
2. `symbol_details_budgets_partial_offsets_and_untruncated_raw_values`：
   options 默认/硬上限与非法值校验、pin 优先级；default/精确 K=5 完整 vs
   K=4 partial `LocationLimit` + K+1 rows/lookahead 计数；重复同坐标不同
   origin/role 不折叠；invalid coords/wrong file id/empty role/越界坏行计数、
   `InvalidLocationRows` partial、全坏行 `NoReadableLocation` 与 cheap
   拒绝零扫描；输出 bytes 精确完整边界/少 1 字节/`metadata-only` 边界/低于
   metadata 的 `OutputByteBudgetTooSmall`、独立 JSON 复算；300KB 长
   signature typed budget error、5KB medium 精确边界完整返回、5000+ bytes
   raw role 预算不足整条省略 partial 且不截断。
3. `symbol_details_read_budget_line_index_cache_cross_file_charge_and_deadlines`：
   真实 SCIP api_fn 6 行跨 2 文件/origin/role：spy hook 只收到每个文件各一次
   before/after（`[header_len, impl_len]`），同文件后续行/不同 origin role
   复用缓存；`line_indexes_built=2`、bytes scanned 精确和。`max_source_read_bytes`
   = header_len 与 header+impl-1 返回 `SourceReadBudget` partial（第 2 文件
   未扫描且未调用 hook）、恰好总字节完整；hook 拒绝 before/after/deadline
   与 #104 一致的 typed `Budget`；unknown handle 零 hook；cheap 拒绝行零
   扫描且只给有效文件计费。
4. `symbol_details_ten_k_to_hundred_k_unrelated_symbols_and_locations_stay_bounded`：
   公开合成索引注入 10,000 → 100,000 个无关符号 + 位置后，查询目标符号
   details 的 `location_rows_accessed=1`、`candidate_rows_read=1`、
   `line_indexes_built=1`、bytes scanned 不变，SQLite VM steps **60 → 60**
   （Windows/WSL 本机 debug 观测；合成数据只证明实际 SQL work，不是生产
   延迟基准）。
5. 模块单测 2 项：`EXPLAIN QUERY PLAN` 断言 symbols PK / idx_symloc_symbol /
   files PK 无 `SCAN`/`TEMP B-TREE`；compact projection 公式与真实
   `serde_json` 长度（含 Unicode/引号）一致。

可复跑命令：

```bash
cargo test --locked -p xref-index --test symbol_details -- --test-threads=4 --nocapture
cargo test --locked -p xref-index --lib symbol_details -- --nocapture
cargo test --locked -p xref-index --test symbol_location
cargo test --locked -p xref-index --test scip_dual_config --test scip_generated_header
cargo test --locked -p xref-index --test refs_exact_path
cargo test --locked -p xref-index --test scip_relationships
cargo test --locked -p xref-index --test scip_relationship_neighborhood
cargo fmt --all -- --check
cargo clippy --locked -p xref-index -p xref-server -p xref-cli --all-targets -- -D warnings
```

既有 Ubuntu/Windows `ci.yml` 与 macOS `ci-macos.yml` 执行
`cargo test --locked --workspace` 覆盖本新增测试的三平台。fixture 仅用
Git 仓库创建/提交 + 现有 L1/SCIP index/import 路径，不依赖 Git blame ≥2.45
门槛；macOS 上 `core.precomposeunicode=false` 在写文件与 `git add` 前持久
写入本地仓库配置。

## 明确限制

- 库层切片 `xref-index` 语义不变；#286 仅在 `xref-server` 接通默认只读
  HTTP sibling `GET /api/v1/symbols/details`（不改 #104/#105、库层 SQL/
  投影或 CLI/Web/MCP/context/retained/`INDEX_FORMAT`/图数据库/授权/导入
  重构；#307/#308 后新增 HTTP context item 与 MCP context 第八分支薄消费者），不保存未持久化的
  documentation/签名/推断调用，不改 #278/#279/#280/#281/#282/#283/#284
  行为。
- 本切片无 origin filter（逐条列所有已存 origin 的真实 location 行并标
  origin）；无 cursor/session/自动续页，结果只是 bounded deterministic list，
  不称完整所有 locations。优先单 location API `symbol_location_by_id` 保持
  原样。
- metadata 是 symbol 行持久化值，不是所有 producer 的独立签名/某 location
  的 origin；无本地 location 的 external/占位与 unknown handle 区分是
  “本快照无存储行”/typed not found，不是跨仓语义判断。
- 高扇出 10k→100k 对照是公开合成数据上的实际 SQLite rows/VM step 证据，
  不代表真实 producer 语料或生产延迟；真实文件测试仅使用仓库公开临时 Git
  夹具，不含任何私有路径。

## MCP sibling（#289，`openxref_symbol_details`）

`xref mcp` 新增第 23 个只读本地工具 `openxref_symbol_details`，作为既有默认
只读 HTTP `GET /api/v1/symbols/details` 的薄适配，不改变库层 SQL/投影、
HTTP/CLI serve/Web/context、索引格式、部署或授权。输入为闭集 object：
required raw 非空 `snapshot_id`（仅缺失/真正空串/错类型本地 typed 400 零请求；任何非空 raw pin 含纯空白/LF/CR 均 byte-literal 一次编码转发、不 trim/不重编码二次，错 pin 由后端 409 snapshot_mismatch，真实合法纯空白 generation 可 200）
与 required exact signed i64 JSON integer `symbol_id`；可选 strict exact 64-bit
integer `location_limit`（1..=100，default 20）、`max_output_bytes`
（1..=262144，default 262144）、`max_source_read_bytes`（1..=67108864，default
8388608），省略时不发送让 HTTP 默认值生效；本地结构非法返回 typed 400 零后端
请求，可表示的 0/负数/越界业务值一次转发保留后端 pin-priority 与 typed 400，
绝不 clamp。每次合法调用仅一次固定 loopback GET，无 capability preflight、
隐式 pin、re-pin、retry、自动分页、隐式 source 读取或 fallback。

成功 `structuredContent` 直接等于 #286 闭集 24 字段响应（无 wrapper，text JSON
相等），完整保留 null/raw metadata、严格升序 raw locations 的 role/origin/
confidence、0-based half-open UTF-8 byte offsets 与 raw 1-based byte line/column
（绝不转 UTF-16）、三态 `locations_status`、可空 `partial`、`work`、options 回显
及 compact core `output_bytes`。适配器 fail-closed 校验身份 echo、role/坐标
算术、status/partial/work/budget 耦合、独立重算 compact core `output_bytes` 等于
`work.output_bytes` 且 `<= max_output_bytes`；200 错 pin typed 409
`snapshot_mismatch` + re-pin hint，畸形 200 typed internal，后端 typed
400/404/409/500（含 `symbol_details_output_byte_budget_too_small`）原样透传。
真实 local Git A/B + dirty C、两独立 SCIP origins、HTTP/MCP 对拍、K+1/options/
source budget/错误/本地零请求及 mock 畸形负控由
`crates/xref-cli/tests/mcp_symbol_details_serve.rs` 覆盖；`tools/verify_mcp_sdk_interop.py`
同步 23-tool inventory、schema/annotations 与真实 SDK workflow，历史 22-tool
报告继续按 #253 档位验证。

## Web sibling（#291，固定快照选中符号的有界 details 面板）

Web 在既有 Symbol prefix/substring/qualified 候选结果行提供显式可键盘访问的
`Details` 操作与 `.symbol-details-panel` 面板，仅用户主动选择时向当前固定
pin + 确切 symbol_id 发一次 `GET /api/v1/symbols/details`；按 capabilities
endpoints 判断不可用，非安全整数/未知/409/typed 错误 fail closed；原样展示
#286 nullable metadata、symbol/raw per-location role/origin/confidence、
UTF-8 byte column 标签、三态与四种 partial reason/有界 returned/accessed/
work/options，并绑定请求生命周期避免迟到响应覆盖。仅 Web 读取/展示与文档
测试，不改 API/索引/授权/MCP/graph。详见 `docs/web-symbol-details.md`；
hermetic `web/tests/web-symbol-details.spec.ts` 与真实 Git/SCIP 两 origins
`web/tests/web-symbol-details-real.e2e.ts` 覆盖。

## HTTP context batch item（#307，`POST /api/v1/context` `symbol_details`）

#307 仅扩展既有 HTTP `POST /api/v1/context`，新增第八种闭集 item
`symbol_details`；#308 在既有 MCP `openxref_context` 增加同形状第八分支
（仍 27 工具/原始 discovery 顺序），Web/retained/独立 GET
`/api/v1/symbols/details`、权限/索引/capabilities 均不变。字段只有
required `kind="symbol_details"` + exact signed i64 JSON integer `symbol_id`
（wire 范围全有符号 i64，`>2^53` 不浮点舍入；缺失/非整数/`1.0`/指数/超 i64/
字符串/bool/null/数组/对象/错型请求级 400 无 item work；合法 i64 `<=0` 为
item-local 400 `bad_request` 保留 sibling），以及 optional omitted-only 严格
JSON 无符号整数 `location_limit`（1..=100 默认 20）、`max_output_bytes`
（1..=262144 默认 262144）、`max_source_read_bytes`（1..=67108864 默认
8388608）；显式 null/负数/浮点/`1.0`/指数/字符串/bool/数组/对象/超 usize/
未知字段（含 item 级 pin/`snapshot_id`/`root`/`path`/`origin`/`cursor`）
请求级 400，合法 wire 越业务界限/item `symbol_id<=0` 为 item-local
`bad_request` 不 clamp。继承 batch 顶层 exact pin（错 pin 批级 409
`snapshot_mismatch` 优先，无 CURRENT fallback），复用
`Searcher::symbol_details_with_budget` 与 #286 闭集 24 字段 JSON 投影；成功
`data` 与同 pin 同 options 的直接 GET 逐字段一致（含 metadata/null、raw
locations/UTF-8 byte 列、status/partial/work、compact core `output_bytes`），
unknown id 为 item-local 404 `not_found`，metadata 超过 `max_output_bytes`
为 item-local 500 `symbol_details_output_byte_budget_too_small`（不截断），
其他 #286 错误映射保持 item-local 并保留 sibling。

共享 source work：item 内层 `max_source_read_bytes` 先检查，耗尽返回成功 item
且 `partial.reason="source_read_budget"`（不吞 sibling）；外层 batch 8 MiB
`ContextWorkBudget` 通过同一 `SearchReadBudget` hook 在实际 pinned content
新建 line-index 扫描前准入、扫描后按真实字节计入 `work.file_bytes_read`。
同 item 同文件 cache hit 不重复读/计费，跨 item 各自重扫计费；已扫描后才
invalid 并最终 `no_readable_location` 的候选仍计实际字节；unknown/
no stored/metadata 过早拒绝为 0 字节。大 item cap（如 64 MiB）不能绕过外层
8 MiB：外层 admission 拒绝返回 typed
`batch_limit_exceeded(request_work_bytes)` 无 data、后续 skipped，保留此前
合法 sibling；外层 deadline 同样保持独立 typed `batch_deadline_exceeded`。
完整 `data` 进入共享 2 MiB 响应预算。新增 additive
`work.symbol_details_items_ok` 对所有 HTTP 200 context 响应出现；宽容客户端
可忽略，严格旧闭集 `context-response.schema.json` 消费者须同步新版 schema，
旧 MCP/archive 响应缺该字段仍可由既有 MCP 薄适配对旧 kind 请求透传。测试见
`crates/xref-server/tests/symbol_details.rs`
（`symbol_details_context_batch_real_git_scip_shared_work_and_parity`、
`symbol_details_context_batch_response_cap_typed_error_and_skipped`、
`symbol_details_context_large_item_cap_cannot_bypass_batch_8m_boundary`）、
`crates/xref-server/src/lib.rs` 单测
`context_symbol_details_deadline_budget_scans_and_zero_source_paths`、
`tools/test_api_v1_schema.py` 真实 TCP/ schema 用例及
`tools/test_bench_agent_workflow_ab.py` 报告验证回归。

## MCP context 第八分支（#308，`openxref_context` `symbol_details`）

#308 仅向既有 27 工具/原始 discovery 顺序不变的 MCP `openxref_context` 增加
第八种闭集 item，单次 `POST /api/v1/context` 薄转发给 #307 HTTP item，不新增
工具/GET/独立 evaluator/源码缓存/本地预算计费/索引/HTTP 契约。本地 schema
required exact signed i64 `symbol_id`（>2^53 精确；合法 <=0 转发 HTTP
item-local bad_request）与 optional omitted-only strict unsigned integer
`location_limit`/`max_output_bytes`/`max_source_read_bytes`（schema
minimum 0/maximum u64max/default 20/262144/8388608，业务范围委托 HTTP
defaults；null/负/浮点/1.0/指数/字符串/bool/数组/对象/超 usize/未知字段本地
typed 400 零请求；0/>max 原值转发保留 sibling）。响应 `response`/`limits`/
`work` 逐字段等于同 pin 直接 HTTP batch，`data` 等于同 pin GET 闭集 24 字段；
unknown 404、metadata-too-small 500、内层 `source_read_budget` partial 成功与
外层 `request_work_bytes`/deadline typed limit 无 data/尾部 skipped 区分；
共享 source work 由 HTTP 权威计费、MCP 不重复计费/不跨 item cache。旧
archive/mock 缺 `symbol_details_items_ok` 对旧 kind 请求透传，请求或响应含
`symbol_details` 则 fail-closed typed internal。普通 parser 与 exact_path refs
raw-forwarding 分支均接受新 item（真实 v2 cursor 混批、raw `1.0`/`1e0` 本地
零 POST、语义业务错误一次 POST 保留 refs sibling）。测试见
`crates/xref-cli/tests/mcp_stdio.rs`（mock 单 POST/raw/旧响应负控）、
`crates/xref-cli/tests/mcp_context_symbol_location_serve.rs`（真实 Git/SCIP
A/B+dirty C、真实 odd >2^53、8×1MiB 共享预算、exact cursor 混批与 409）、
`tools/verify_mcp_sdk_interop.py`（官方 SDK 1.27.0，121 checks，A=152/B=144）。
