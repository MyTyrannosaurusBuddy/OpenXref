# Opt-in retained 固定代单文件符号大纲 HTTP 适配（#210 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有十条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`）之外挂载既有
单文件符号大纲 `GET /api/v1/file/symbols`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；
  file/symbols/include/files/symbols/tree 无搜索期限）。
- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十一条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；file/symbols 行为不受该 deadline 影响。

既有十四个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198
+blame、#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline、
#203 +files 默认/显式 deadline、#206 +tree 默认/显式 deadline、#208 +include
默认/显式 deadline）保持原路径集不变（`file/symbols` 仍 404），默认/显式
search deadline 语义兼容；不修改默认 `serve()`、`AppState`、默认 Router、
CLI/MCP/Web、OpenAPI/公开 schema、索引格式、热管理/GC/自动激活，也不新增
任何其它路由。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `V1FileSymbols`、`ApiQuery`、`v1_file_symbols_in`、
  `Store::outline_symbols_in_file`、`Searcher::read_file`（固定代 pack read）
  与 `Utf16LineIndex`；无第二套 SQL、筛选、符号层级/排序或 UTF-16 计算。
- **无 pin 兼容**：`snapshot_id` 未出现时选择
  `RequestGenerationSelector::Default`，在 admission 前捕获当前内存 default
  pool ownership；单代/切换 default 后同代 payload、status、Content-Type、
  Content-Length 与默认单代 HTTP 逐字节一致。retained service 未初始化
  default 时，无 pin file/symbols 返回 typed 503 `busy`（`retryable=true`，
  `Retry-After: 1`，继承 #200），不冷加载、不读 `CURRENT`、不回落驻留代；
  显式 pin 仍可工作。
- **严格 pin**：`snapshot_id` 出现时按一次解码后的原样字节作为
  `Pinned(raw)`（不 trim），只选择已驻留固定代；空/空白/非法/未知/非驻留/
  `CURRENT`/穿越路径均返回 409 `snapshot_mismatch`（不进入 admission、不
  cold-load、不回落默认、不读 `CURRENT`）。pin 校验先于 `origin` 拒绝和源
  `path` 404；缺失/非法/重复 known query 参数等提取期 400 仍先于 handler pin。
- **请求/返回保持默认语义**：`path` 必填 opaque decoded string，源不存在
  404 `not_found`；`limit?` 缺省 500、`clamp(1, 2000)`（合法 `0` 映射到 1，
  `2001`/更大值映射到 2000）；`include_variables?`/`include_fields?` 默认
  false 且相互独立；`origin` 出现即 400（包括空值 `origin=`；不宣称
  origin-aware outline）。未知 query 参数忽略。`Store::outline_symbols_in_file`
  仅 `JOIN symbols s JOIN symbol_locations l ON l.symbol_id=s.id` 并按
  `l.file_id` 筛选，分别排除 `s.kind != 'variable'`/`s.kind != 'field'`，
  `ORDER BY l.line, l.col, l.id LIMIT limit+1`；返回的是具体位置列表，
  **同一 `symbol_id` 的 declaration/definition/多位置可重复出现**，不去重、
  不按 role 筛选、不改变层级或排序。`origin` 请求参数一律 400；本路由响应
  字段不含 `origin`/`role`，对 schema 实际 SQLite 行中可能存在的同 ID 多
  origin/role 或异常 byte 仅按既有 SQL 行与 UTF-16 算法原样输出，不新增
  语义承诺、也不擅自修正既有行为。`truncated = rows.len() > limit`，随后
  `truncate(limit)`，用 `limit+1` 真实证明截断；空 list 合法。
- **成功闭集**：`snapshot_id,path,symbols,truncated`；每个 symbol 闭集
  `symbol_id,name,kind,start_byte,end_byte,start_line,start_character,end_line,end_character`，
  取自实际 SQL 行与固定 pack 内容：`start_byte/end_byte` 是既有原始 u32
  字节坐标，行列由 `Utf16LineIndex` 在既有 `String::from_utf8_lossy` 文本上
  计算（0-based 行、UTF-16 code unit 字符偏移；SMP emoji 计 2 个 UTF-16
  unit；越界/非 char boundary 向内部边界收缩，保持既有行为不“修正”）。
- **捕获边界**：symbols/位置来自当前固定 snapshot 的 SQLite
  `symbols`/`symbol_locations`/`files` 行，正文/坐标来自该固定代 content
  pack；不读取工作树 dirty/untracked 或 live worktree 额外文件；pinned
  `GET /api/v1/file` 同 pin 可读回该代 raw Git 内容。A→B 后旧 A 显式 pin
  仍读 A 的 symbols 与正文，不按实时源码或 B 的行位置转换；不同 generation
  同名路径不串，跨代 pin 必 409。成功响应复用 `owned_json_response`，
  同代字节与默认 HTTP 一致。

## 准入、ownership 与只读

- 选择发生在 admission 之前：`PreparedRequest` 在进入 #188 bounded admission
  前固定 selected generation pool ownership，覆盖排队、checkout、outline 查询、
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
- `GET /api/v1/file/symbols` 注册为 axum `get()`，HEAD 走默认 GET-only
  fallback（同 status/Content-Type/Content-Length、空 body），POST/PUT/
  DELETE/PATCH/OPTIONS 为 405；未挂载路径（旧构造器 file/symbols、任何
  构造器 descendants/health）404。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺 `path`、畸形/重复 query、非法 bool/limit、`origin` 出现（含空） | 400 | `bad_request` | 有效 pin 下与默认单代 HTTP 同 status/code/message/字节 |
| 显式 pin 空/非法/未知/非驻留/CURRENT/穿越 | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异）；priority 先于 origin/path |
| `path` 不在固定 snapshot | 404 | `not_found` | 不读 live filesystem |
| 成功（含空 symbols / 截断 / 4 种 filter 组合 / limit 0..大值） | 200 | — | 闭集成功 envelope |
| 无空闲连接、队列满/超时、未初始化 default | 503 | `busy` | `retryable=true` + `retry-after: 1`；no-idle 503 vs 默认 500 继承 #191 |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；file/symbols 不受 search
execution deadline 影响，`..._with_deadline(ZERO)` 仅使同一路由集的
`GET /api/v1/search` 返回 typed 504 `search_deadline_exceeded`，
file/symbols/include/files/symbols/tree 仍正常 200。

## 真实测试与范围

`crates/xref-server/tests/retained_http_file_symbols.rs`（4 项，真实 Git
A/B/C C/C++/Java fixture、SQLite `symbols`/`symbol_locations`/`files` 行与
raw Git blob 独立 byte→UTF-16 oracle、默认单代 HTTP 逐字节 parity、real
TCP、确定性 admission/checkout/body gate、zero-linger RST、CURRENT tombstone
与 index/Git 指纹）：

- **固定代/oracle/路由/chain**：A/B/C 同路径 `src/shift.c` 与
  `src/outline.c` 源码/符号范围变化、`src/Outline.java` class/field/method/
  variable、同名不同文件 `src/one/same.c`/`src/two/same.c`、A-only/B-only/
  C-only 增删与 live dirty/untracked 修改；真实 C forward declaration +
  definition 两位置共享同一 `symbol_id`（保留重复不去重）与同一行多符号；
  SQLite 行 + raw Git blob 独立 oracle 逐项核对排序/filter/limit+1 与
  byte→UTF-16 坐标（CRLF、中文、emoji/SMP、末尾换行/无换行、原始字节范围
  精确等于符号名）；A/B/C 固定 pin（显式 pin 同时 CURRENT=tombstone）与默认
  同 pin HTTP 逐字节 parity，同 pin GET file 返回 raw Git 行内容，live dirty
  不泄漏；四种 filter 组合独立、limit 0/1/2/3/default 500/2000/2001/999999、
  真实 >2000 位置（2005 个真实函数）按 cap/末项/truncated；合法空文件/
  纯注释无符号、缺路径 400、空 path/空白 path 404、`src/special dir/中文 空格+100%.c`
  特殊路径及 raw URL 一次 form decode（`+`/`%20`/`%2B`/`%2F`/`%E4...`/`%25`）
  与原样 path 回显；unknown query 字节一致；错误/origin 含空/limit 畸形/pin precedence/
  零 admission/零 cold-load、CURRENT tombstone；HEAD fallback/405；
  索引/Git 指纹不变。
- **deadline/构造器兼容/no-default**：新默认/显式 deadline 构造器
  file/symbols/include/files/symbols/tree/search parity；`_with_deadline(ZERO)`
  search 504 `search_deadline_exceeded` 且 slot/permit/checkout 回收、其余
  路由 200；旧 14 构造器 file/symbols 404；旧 search/symbols/files/tree/
  include 默认/显式 deadline 兼容；错误矩阵/坏 pin precedence 零
  admission/queue；无 default 503 busy `Retry-After: 1` 零
  admission/cold-load，显式 pin 200。
- **admission/checkout/queued RST/timeout**：default A file/symbols 请求排队
  并在 admission 前捕获 A，default 切 B 后释放仍返回 A（与 B 新 no-pin
  payload 不同），新 no-pin 返回 B；queue saturated 503 busy；A external
  checkout no-idle 503 不抢占而 B 可读、释放恢复；真实 TCP zero-linger
  queued RST 清理 waiter 零额外 execution；短 queue_timeout 150ms 真实 503
  busy `Retry-After: 1`、`queue_timeouts=1`、零额外 execution。
- **body gate/HEAD/direct drop/RST**：首帧 gate 挂起 worker 空闲、default
  A→B 可切、B 可读、A PoolStillReferenced、C CapacityExceeded；HEAD 200 同
  status/content-type/content-length 空 body 且仍持有 A；drain 字节一致持久
  A、释放 A/加载 C；direct Router 未 poll Response drop 释放 A；zero-linger
  RST 命中 gate 释放 A/允许 C；history active/pending=0、只读指纹不变。
- 未声称生产热切换/部署/自动 GC/其它新路由；既有 default serve/AppState/
  CLI/MCP/Web/OpenAPI/schema/索引格式未改；未发现既有 file/symbols 生产缺陷
  需另立反例。
