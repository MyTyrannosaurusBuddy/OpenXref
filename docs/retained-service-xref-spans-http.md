# Opt-in retained 固定代 xref evidence spans HTTP 适配（#212 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有十一条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`）之外挂载既有 xref evidence spans
`GET /api/v1/xref/spans`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；xref spans/
  file symbols/include/files/symbols/tree 无搜索期限）。
- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十二条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；xref spans 行为不受该 deadline 影响。

既有十六个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198
+blame、#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline、
#203 +files 默认/显式 deadline、#206 +tree 默认/显式 deadline、#208 +include
默认/显式 deadline、#210 +file_symbols 默认/显式 deadline）保持原路径集
不变（`xref/spans` 仍 404），默认/显式 search deadline 语义兼容；不修改默认
`serve()`、`AppState`、默认 Router、CLI/MCP/Web、OpenAPI/公开 schema、索引
格式、热管理/GC/自动激活，也不新增任何其它路由。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `V1XrefSpans`、`ApiQuery`、`v1_xref_spans_in`、
  `Store::spans_in_file`/`includes_in_file`、`Searcher::read_file`（固定代
  pack read）、`Utf16LineIndex`、origin 可见性策略、evidence/segment/include
  row/byte 预算、response byte 预算与 partial reasons；无第二套 evidence SQL、
  origin 策略、筛选/排序/截断规则或默认 handler。
- **无 pin 兼容**：`snapshot_id` 未出现时选择
  `RequestGenerationSelector::Default`，在 admission 前捕获当前内存 default
  pool ownership；单代/切换 default 后同代 payload、status、Content-Type、
  Content-Length 与默认单代 HTTP 逐字节一致。retained service 未初始化
  default 时，无 pin xref spans 返回 typed 503 `busy`（`retryable=true`，
  `Retry-After: 1`，继承 #200），不冷加载、不读 `CURRENT`、不回落驻留代；
  显式 pin 仍可工作。
- **严格 pin**：`snapshot_id` 出现时按一次解码后的原样字节作为
  `Pinned(raw)`（不 trim），只选择已驻留固定代；空/空白/非法/未知/非驻留/
  `CURRENT`/穿越路径均返回 409 `snapshot_mismatch`（不进入 admission、不
  cold-load、不回落默认、不读 `CURRENT`）。合法查询的 pin 校验先于文件/范围
  检查；缺失/非法/重复 known query 参数等提取期 400 仍先于 handler pin。
- **请求/返回保持默认语义**：`path` 必填 opaque decoded string，源不存在
  404 `not_found`；`start_line?` 默认 0（0-based），`end_line?` 默认
  `start.saturating_add(2000)`，实际 `end = min(end, start.saturating_add(5000),
  lines.len())`；`start > lines.len()` 或 `end < start` 为 400；`start ==
  lines.len()`（含 EOF 空页、`end == start` 空 window）合法返回空
  spans/includes；`cap?` 默认 20000 并 `clamp(1, 20000)`（`cap=0` 等同 1，
  超大值等同 20000）。`origin?` 原样保留既有策略：文件有 coverage 且未给
  origin → 非 L1（L2）；指定且有该 origin coverage → 仅该 origin；未知/
  空 `origin=` 或无 coverage 文件 → 回退 L1；不自行修改未知/空 origin 语义。
- **返回闭集与预算**：成功 envelope 闭集 `snapshot_id,path,start_line,end_line,
  complete,truncated,response_bytes,partial_reason,includes_truncated,
  spans_truncated,includes_skipped_invalid,work{definition_rows,
  reference_rows,include_rows,include_target_bytes},spans,includes`；span 闭集
  `start_line,start_character,end_line,end_character,name,kind,role,status,
  symbol_id,candidate_count,candidate_count_raw,origins,scheme,confidence,
  confidence_scope,incomplete,partial_reason,primary_is_final,
  candidates_truncated`；include decoration 闭集 `start_line,start_character,
  end_line,end_character,target,quoted`。坐标由 `Utf16LineIndex` 在既有
  `String::from_utf8_lossy` 文本上从 SQLite 字节位置计算（0-based 行、
  UTF-16 code unit 列；SMP emoji 计 2 units，越界/非 char boundary 向内部
  收缩保持既有行为）。`confidence`/`confidence_scope` 按既有
  `current_confidence`/`confidence_scope` 映射（`exact` 显示为
  `heuristic`/`import`，其余 `current`）。
- **include decorations**：`includes_in_file` 按 `line,col` 顺序（0-based
  输出），仅接受实际记录 `col` 指向 `target` 的行；同 line 多处相同 target
  按实际 col 分别输出，不 `find` 猜位置；越界/错 col/错 target 不输出虚假
  decoration 并计入 `includes_skipped_invalid` 且不置 truncated。include
  row 上限 4096（扫描 sentinel 4097）、target 字节上限 2 MiB，均由既有 store
  规则原样保留。
- **evidence/预算规则原样保留**：`spans_in_file` 使用既有
  `evidence_limit = (cap+1).saturating_mul(64).clamp(4096, 16384)` + sentinel、
  两层 definition/reference row budget、单 span 64 overlap segments 上限、
  全局 131072 segments budget、distinct byte range 先选后合并 evidence；
  `cap` 仅裁剪最终 span 列表且截断不改写已选 span 的完整 evidence；同一 range
  多 origin/多候选合并保留；`partial_reason`/`incomplete`/`primary_is_final`
  原样。响应总预算 2 MiB（envelope 预留 1024；spans 先序列化占优，includes
  用剩余预算）；`response_bytes` 是已序列化 span/include item 大小之和（不是
  HTTP 总字节），`partial_reason` 由既有 span cap/segment/row budget、span
  response byte budget、include row/byte budget、include response byte budget
  组合拼接；不为适配修改旧规则。
- **捕获边界**：spans/includes/evidence 来自当前固定 snapshot 的 SQLite 行与
  固定代 content pack；不读取工作树 dirty/untracked 或 live worktree 额外
  文件；pinned `GET /api/v1/file` 同 pin 可读回该代 raw Git 内容。A/B/C 同名
  路径正文、definition/reference/include 位置/候选变化不串；A→B 后旧 A 显式
  pin 仍读 A，不按实时源码或 B 行位置转换。

## 准入、ownership 与只读

- 选择发生在 admission 之前：`PreparedRequest` 在进入 #188 bounded admission
  前固定 selected generation pool ownership，覆盖排队、checkout、spans 查询、
  pack 读取、序列化与 HTTP body 生命周期；default 切换不改变已入队请求。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接/无 default → 503 `busy` `retryable=true` +
  `retry-after: 1`（no-idle 503 vs 默认 AppState 500 继承 #191 opt-in
  差异）。客户端在 queued 阶段真实 TCP zero-linger RST 清理 waiter 计入
  `queue_cancelled_total` 且不启动 blocking work；排队超过 `queue_timeout`
  返回 503 `busy` 且不增加 execution。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、HEAD（默认 GET fallback 后 body 剥离）、直接 Router 未 poll
  Response drop、真实 TCP zero-linger RST 均只在 body/guard drop 时释放；
  A body 持有时 B 可读、A 不能 release（`PoolStillReferenced`）、C 容量拒绝；
  drain/RST/drop 后释放、A 可 release、C 可 `pin_generation`/读取。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments；
  Git fixture 工作树/`.git`/对象库指纹保持不变；不创建 history session。
- `GET /api/v1/xref/spans` 注册为 axum `get()`，HEAD 走默认 GET-only fallback
  （同 status/Content-Type/Content-Length、空 body），POST/PUT/DELETE/PATCH/
  OPTIONS 为 405；未挂载路径（旧构造器 xref/spans、任何构造器 descendants/
  health）404；未知 query 参数忽略且字节一致。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺 `path`、畸形/重复 query、非法 start/end/cap、start>lines.len、end<start | 400 | `bad_request` | 有效 pin 下与默认单代 HTTP 同 status/code/message/字节 |
| 显式 pin 空/非法/未知/非驻留/CURRENT/穿越 | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异）；priority 先于文件/范围 |
| `path` 不在固定 snapshot | 404 | `not_found` | 不读 live filesystem |
| 成功（含空 window/EOF 空页、cap 截断、evidence/segment/include/byte 预算） | 200 | — | 闭集成功 envelope + 既有 partial_reason |
| 无空闲连接、队列满/超时、未初始化 default | 503 | `busy` | `retryable=true` + `retry-after: 1`；no-idle 503 vs 默认 500 继承 #191 |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；xref spans 不受 search
execution deadline 影响，`..._with_deadline(ZERO)` 仅使同一路由集的
`GET /api/v1/search` 返回 typed 504 `search_deadline_exceeded`，
xref spans/file symbols/include/files/symbols/tree 仍正常 200。

## 真实测试与范围

`crates/xref-server/tests/retained_http_xref_spans.rs`（5 项）：

- **固定代/oracle/路由/parity/chain**：真实 Git A/B/C fixture（`src/spans.c`
  CRLF/中文/emoji/与 A/B/C 不同正文/定义/ref/include target 变化，
  `src/unicode.c` CRLF+emoji+无尾换行，`src/no_coverage.c` A/B/C L1，
  `src/covered.c` L1+真实两个 SCIP origin `scip-a`/`scip-b` coverage 与多候选/
  同 range 合并/不同 range 重叠 evidence，`src/dup.py` 同行两 import 同 target
  `foo` 实际 col 8/13 与 B 代可加载 SQLite 错 col metadata，`src/adj/use+plus.c`/
  `use plus.c`/`use%2B.c`/`use+%2B.c` 特殊路径，long.c >6000 行，empty.c）；
  独立 raw Git blob byte→UTF16 坐标 + SQLite rows/target/symbol/work/include
  oracle 与默认同 pin HTTP 字节 parity；A/B/C 显式/默认 pin、live dirty/
  untracked 不泄漏、同 pin GET file raw Git 行；L1 + 双 SCIP origin
  no-origin(L2)/scip-a/scip-b/unknown/空 origin fallback L1 与无覆盖文件；
  真实多候选/重叠 evidence 的 status/symbol_id/name/kind/scheme/confidence/
  confidence_scope/candidate_count/candidate_count_raw/candidates_truncated/
  origins/incomplete/partial_reason/primary_is_final 显式断言；distinct range
  cap=0/1/2/3/999999 与合并 evidence 保留；cap=0 等同1、大值等同20000；
  raw URL `+`/space/`%2B`/`%252B`/`%252B` 一次 decode；空 window/EOF 合法空页、
  start>lines/end<start 400、默认 2000/窗口 5000/>5000 行边界；unknown query
  字节一致；错误矩阵/提取期400先于pin/错pin先于文件范围/404/pin 409 零
  admission/零 load/CURRENT tombstone；HEAD fallback/405；旧 16 构造器
  xref/spans 404；CURRENT/index/Git 指纹不变。
- **deadline/构造器兼容/no-default**：新默认/显式 deadline 构造器
  xref spans parity/oracle；`_with_deadline(ZERO)` search 504
  `search_deadline_exceeded` 且 slot/permit/checkout 回收、xref spans/files/
  symbols/tree/file_symbols/include 200；旧 search/symbols/files/tree/include/
  file_symbols 默认/显式 deadline 构造器 xref/spans 404 且旧 deadline 兼容；
  错误矩阵/坏 pin precedence 零 admission；无 default 503 busy `Retry-After: 1`
  零 admission/cold-load，显式 pin 200。
- **admission/checkout/queued RST/timeout**：default A xref spans 请求排队并
  在 admission 前捕获 A，default 切 B 后释放仍返回 A（与 B 新 no-pin payload
  不同），新 no-pin 返回 B；queue saturated 503 busy；A external checkout
  no-idle 503 不抢占而 B 可读、释放恢复；真实 TCP zero-linger queued RST
  清理 waiter 零额外 execution；短 queue_timeout 150ms 真实 503 busy
  `Retry-After: 1`、`queue_timeouts=1`、零额外 execution。
- **body gate/HEAD/direct drop/RST**：首帧 gate 挂起 worker 空闲、default
  A→B 可切、B 可读、A PoolStillReferenced、C CapacityExceeded；HEAD 200 同
  status/content-type/content-length 空 body 且仍持有 A；drain 字节一致持久
  A、释放 A/加载 C；direct Router 未 poll Response drop 释放 A；zero-linger
  RST 命中 gate 释放 A/允许 C；history active/pending=0、只读指纹不变。
- **limits/evidence/response budgets**：真实 fixture 验证 4096-row evidence
  limit + sentinel（cap=1: work.reference_rows=4097、incomplete/partial_reason=
  row budget、primary_is_final=false、candidate_count/raw/origins、低 cap 截断；
  cap=100 时 limit 升到 6464，同 4097 行完整 resolved/complete，正控 formula
  clamp 生效）；
  单 span 64 segment cap（长 span ambiguous/incomplete/candidates_truncated/
  reason segment cap、窄 span 仍 resolved）；131072 aggregate segment budget
  （128 nested groups 消耗 1024 segments/组，最后 32 span 保守 ambiguous/
  incomplete reason segment budget）；include row cap 4096+4097 sentinel；
  include 2 MiB target byte budget + response byte budget；5000 长名 span
  response byte budget 保留首序列；spans 优先于 includes 的 include byte
  cut；每项核对 `response_bytes` = 已序列化 item 大小之和（非 HTTP total
  bytes）、HTTP body ≤2 MiB、complete/truncated/flags/reason/work 与独立
  SQL/item 计算一致。
- 未声称生产热切换/部署/自动 GC/其它新路由；既有 default serve/AppState/
  CLI/MCP/Web/OpenAPI/schema/索引格式未改；未发现既有 xref spans 生产缺陷
  需另立反例。
