# Opt-in retained 固定代单跳 relationships HTTP 适配（#214 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有十二条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`）之外挂载既有单跳存储
关系读取 `GET /api/v1/relationships`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；relationships/
  xref spans/file symbols/include/files/symbols/tree 无搜索期限）。
- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十三条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；relationships 行为不受该 deadline 影响。

既有十八个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198
+blame、#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline、
#203 +files 默认/显式 deadline、#206 +tree 默认/显式 deadline、#208 +include
默认/显式 deadline、#210 +file_symbols 默认/显式 deadline、#212 +xref_spans
默认/显式 deadline）保持原路径集不变（`relationships` 仍 404），默认/显式
search deadline 语义兼容；不修改默认 `serve()`、`AppState`、默认 Router、
`/api/v1/context` 接入、CLI/MCP/Web、OpenAPI/公开 schema、索引格式、关系
推断/图遍历/SQL/预算、热管理/GC/自动激活，也不新增任何其它路由。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `V1Relationships`、`ApiQuery`、`v1_relationships_in`、
  `Searcher::relationships_one_hop`、`relationship_page_json`、
  `relationship_query_api_error`；无第二套关系 SQL、端点/身份推断、图遍历、
  预算或伪造位置字段。retained typed-error 映射补充传递既有
  `relationship_origin_index_missing` 409
  （同默认 HTTP 错误 code/message）。
- **显式非空 pin（既有 trim 契约）**：与其他 adapters 不同，原
  `GET /api/v1/relationships` 显式要求非空 `snapshot_id` 并先 `str::trim`
  再比较。缺失、空或纯 whitespace -> typed 400 `bad_request`
  （`snapshot_id is required ... must be non-empty`，不回落 default 捕获、
  不返回 503/409）；合法带前后空白的内存驻留 A pin 按既有 trim 语义选择 A，
  不重复 URL 解码（`%2520` 只解一次，trim 后仍不等于 A -> 409
  `snapshot_mismatch`）。trim 后未知/非驻留/`CURRENT`/穿越路径 -> typed 409
  `snapshot_mismatch`，不 cold-load、不回落 default、不读 `CURRENT`。
- **优先级**：缺失/非法/重复 known query 参数、畸形数值/布尔/方向提取期 400
  先于 handler pin；有效非空 pin 的错/非驻留 pin 校验先于 direction、limit、
  symbol、origin 索引检查；有效 pin 下 limit 严格性检查先于 unknown symbol
  404；unknown symbol 检查先于显式 origin 复合索引 409（旧 layout 缺索引也
  先 404）。未知 query 参数忽略且响应字节一致。
- **请求/返回保持默认语义**：`symbol_id` 必填 i64，未知 handle 404
  `not_found`；`direction` 严格 `incoming`/`outgoing`，其他 400 且固定不
  回显请求值（避免长不可信输入）；`limit?` 默认 20、严格 `1..=100`
  （0/101/负数/溢出/非数字均 400，绝不 clamp）；`origin?` 仅过滤已存边的
  origin：省略时读取（允许旧 layout）所有 origins；显式出现（包括空
  `origin=` 或 unknown origin）要求对应方向复合索引存在（outgoing：
  `idx_relationships_source_origin`，incoming：`idx_relationships_target_origin`），
  旧 layout 缺索引返回 typed 409 `relationship_origin_index_missing` 与原恢复
  说明（不 rebuild、不 fallback、不返回空成功）；索引存在时未知/空 origin
  返回真实空边列表（不 fallback 到 L1 或其它 origin）。边只按 SQLite
  `symbol_relationships.id` 确定性顺序返回，`LIMIT limit+1` 证明
  `truncated`（100 条真实边与 101+ 条边分别可见/截断）。
- **成功闭集**：envelope `{snapshot_id,symbol_id,direction,origin,limit,edges,
  truncated}`；每条 edge 闭集 `{relationship_id,origin,source_symbol,
  target_symbol,source_symbol_id,target_symbol_id,source_file_id,source_file,
  is_reference,is_implementation,is_type_definition,is_definition}`。不输出
  range/span/location/行号或推断边；`source_symbol`/`target_symbol` 为原始
  SCIP endpoint 字符串，`source_symbol_id`/`target_symbol_id` 为 SQLite
  symbol id；同一 raw key 在同 snapshot 跨 origin 共享 endpoint id，local
  `local N` 按 (origin,document) 作用域各自独立 id；same-name 不同 identity
  保留独立 id；self-loop 合法；空边合法。`source_file_id` 与 `source_file`
  来自 `LEFT JOIN files`：正常 row 及合法 loadable dangling file id row 的
  `source_file_id` 保持整数（不因 join 失败变 null/字符串），仅无对应文件时
  `source_file` 为 null；`source_file` 为已捕获索引路径（可含 Unicode/空格/
  `%2B` 等 opaque 文本，不做 URL 二次解码）。四 flags 原样反映存储关系证据。
- **与 context 契约一致**：默认 HTTP `/api/v1/context` 的 relationships item
  data 与同代 `GET /api/v1/relationships` 响应逐字段一致；retained 构造器
  不挂载 `/api/v1/context`（404），只提供既有单跳关系 GET 的固定代选择与
  ownership。

## 准入、ownership 与只读

- 选择发生在 admission 之前：trimmed pinned selector 在 `PreparedRequest`
  进入 #188 bounded admission 前固定 selected generation pool ownership；覆盖
  排队、checkout、关系 SQL、序列化与 HTTP body 生命周期；default 切换不改变
  已入队请求。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接 -> 503 `busy` `retryable=true` +
  `retry-after: 1`（no-idle 503 vs 默认 AppState 500 继承 #191 opt-in 差异）。
  客户端 queued 阶段真实 TCP zero-linger RST 清理 waiter 计入
  `queue_cancelled_total` 且不启动 blocking work；排队超过 `queue_timeout`
  返回 503 `busy` 且不增加 execution。relationships 明确 pin 所以无 default
  capture 分支；无 default 时缺失/空 pin 仍 400，显式驻留 pin 仍 200。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、HEAD（默认 GET fallback 后 body 剥离）、直接 Router 未 poll Response
  drop、真实 TCP zero-linger RST 均只在 body/guard drop 时释放；A body 持有
  时 B 可读、A 不能 `release_resident`（`PoolStillReferenced`）、C
  `pin_generation` 容量拒绝；drain/RST/drop 后释放、A 可 release、C 可加载。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments，
  不重建/新增 relation index；Git fixture 工作树/`.git`/对象库指纹保持不变；
  不创建 history session。
- `GET /api/v1/relationships` 注册为 axum `get()`，HEAD 走默认 GET-only
  fallback（同 status/Content-Type/Content-Length、空 body），POST/PUT/
  DELETE/PATCH/OPTIONS 为 405；未挂载路径（旧构造器 relationships、任何
  构造器 context/health/descendants）404。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺失/空/纯空白 `snapshot_id`、缺失/畸形/重复 query、非法 direction/limit | 400 | `bad_request` | 提取期 400 优先；空 pin 固定 message；direction 不回显原值 |
| 可解析非空 pin 错/未知/非驻留/`CURRENT`/穿越 | 409 | `snapshot_mismatch` | retained message 为兼容差异；先于 direction/limit/symbol/origin |
| 未知 `symbol_id`（有效 limit 后） | 404 | `not_found` | 先于显式 origin 复合索引检查 |
| 显式 origin（含空）遇到旧 layout 缺复合索引 | 409 | `relationship_origin_index_missing` | 原恢复说明含索引名/fresh index/re-import SCIP；不 rebuild/fallback |
| 成功（含旧 layout 无 origin 查询、空边、100/101+ 行 truncation） | 200 | — | 闭集 envelope/edge；未知/空 origin 当前 layout 为真实空边 |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；relationships 不受 search
execution deadline 影响，`..._with_deadline(ZERO)` 仅使同一路由集的
`GET /api/v1/search` 返回 typed 504 `search_deadline_exceeded`，
relationships/xref spans/file symbols/include/files/symbols/tree 仍正常 200。

## 真实测试与范围

`crates/xref-server/tests/retained_http_relationships.rs`（5 项）：

- **固定代/SCIP protobuf oracle/路由/parity/chain**：真实 Git A/B/C 同特殊路径
  `src/中文 空格%2B.c` 与 `src/other.c` 正文变化 + 每代两次真实 protobuf
  `import_scip`（origin `ctx +%2B` 与 `ctx-b`）生成最终快照；独立原始 SCIP
  edge plan 与 SQLite `symbol_relationships`/`symbols`/`files` 行 oracle
  逐 edge 核对 id/顺序/raw endpoint/origin/source_file_id/source_file/四 flags
  与 snapshot echo；同 raw key Source# 跨 origin 共享 id、`local 0` 跨 origin
  独立 id/key、同名不同 identity（pkg1/pkg2 Dup 同 name 不同 id）、local/
  external endpoint、合法 self-loop、空边、四 flags、A/B/C edge/flag/source
  变化；`Many#` 真实 101 + 100 边：origin A limit100 100 条 truncated=true、
  origin B limit100 100 条 truncated=false、合并 limit100/truncated true、
  default20、limit1；incoming/outgoing、双 origin merge 与显式过滤；默认同
  pin HTTP 逐字节 parity；默认同代 `/api/v1/context` relationships item data
  与 retained GET 响应逐字段一致（context 未挂载 retained）；特殊 origin
  raw URL `ctx+%2B%252B` 一次 form decode 与双编码负控（未知 origin 空边，
  不二次解码）；source path Unicode/空格/% 原样保留；trim pin（`%20` 与
  raw `++` form 空格）200 与默认 HTTP 字节一致、双编码 pin 409；缺失/空/
  纯空白 pin 400 零 admission；wrong/CURRENT/非驻留 pin 409 先于
  direction/limit/symbol；提取期 400 先于 pin；未知 symbol 404；limit
  0/101/负数/溢出/重复 400；direction 严格且长无效值不回显；unknown query
  字节一致；HEAD fallback/405；旧 18 构造器 relationships 404；新 13 路由
  挂载；CURRENT tombstone 不读；CURRENT/index/Git 指纹不变。
- **deadline/构造器兼容/no-default**：默认/显式 deadline relationships
  parity/oracle；`_with_deadline(ZERO)` search 504 且 slot/permit/checkout
  回收、relationships/xref spans/file symbols/include/files/symbols/tree
  200；旧构造器 relationships 404 与旧 deadline 兼容；无 default service
  缺失/空白 pin 400（不 503/default capture、零 admission/load），显式 pin
  200 parity/oracle，坏 pin 409 零 load。
- **admission/checkout/queued RST/timeout**：A pinned 关系请求排队在
  admission 前捕获 A，default 切 B 后释放仍返回 A oracle；B pinned 请求正常；
  queue saturated 503、A checkout no-idle 503 不抢占而 B 可读、释放恢复；
  real TCP zero-linger queued RST 清理 waiter 零额外 execution；短
  queue_timeout 150ms 503 busy/queue_timeouts=1/零额外 execution。
- **body gate/HEAD/direct drop/RST**：首帧 gate 挂起 worker 空闲、default
  A→B 可切、B 可读、A PoolStillReferenced、C CapacityExceeded；HEAD 200 同
  content-type/content-length 空 body 且仍持有 A；drain 字节一致释放 A、
  加载 C 并 oracle 验证；direct Router 未 poll Response drop 释放 A；zero-
  linger RST 命中 gate 释放 A/允许 C；history active/pending=0、只读指纹不变。
- **旧 layout/loadable metadata**：真实 Git+双 SCIP 快照仅改可加载 SQLite：
  一条 edge `source_file_id=999999` dangling 仍保留整数 id 且 `source_file=
  null`，其他 edge source_file 精确匹配 files 行；删除两个复合 origin 索引
  后，无 origin outgoing/incoming 仍 200（旧单列索引），任何显式 origin
  （含空/unknown）outgoing/incoming 均 409 `relationship_origin_index_missing`
  且 default/retained 错误一致、含索引名/fresh index/re-import SCIP、无 edges
  字段；wrong pin/direction/limit/unknown symbol 优先级保持；无隐式 rebuild/
  新索引，CURRENT/index/repo 指纹不变。
- 未声称生产热切换/部署/自动 GC/其它新路由或新关系语义；既有 default
  serve/context/CLI/MCP/Web/OpenAPI/schema/索引格式未改；未发现既有单跳
  relationships 生产缺陷需另立反例。
