# Opt-in retained 固定代 refs HTTP 适配（#196 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式构造的 service-internal
opt-in Router harness
`retained_file_xref_history_refs_router(Arc<RetainedService>)`，在既有
`GET /api/v1/file`、`GET /api/v1/xref`、`GET /api/v1/file/history/pages`
之外挂载既有 `GET /api/v1/refs`（legacy v1 cursor/offset 与 #143
`exact_path` v2）。实现只做薄适配：原样复用既有
`validate_refs_exact_path_query_parameters`、`ApiQuery<V1Refs>`、
`v1_refs_in`、legacy/exact_path 查询与 response builder、既有 stateless
`refs1:` v1/v2 cursor 与 #187 data schema，不新造 refs 查询、cursor、
响应字段或公开 schema。

既有的 `retained_file_xref_router`（#191）与
`retained_file_xref_history_router`（#194）保持原路径集不变：`refs` 在旧
构造器中仍为 404。新构造器只额外增加 `GET /api/v1/refs`，不改变默认
`xref serve`、`AppState`、默认 Router、CLI/MCP/Web、OpenAPI/公开 API
schema、索引格式、管理 HTTP API、目录历史、search/其他路由或部署；
不新增 watcher/GC/删除/远程 token/跨项目 root 选择。

## 选择、固定代与 stateless cursor 语义

- legacy refs（无 `exact_path`）：无 `snapshot_id` 时在 **admission 之前**
  捕获当时内存默认代的 `PreparedRequest`/pool ownership（不读 `CURRENT`）；
  显式 `snapshot_id` 按字节原样作为 `Pinned` 选择器，只选择已驻留固定代，
  不 trim、不 cold-load、不回落默认代。空/空白/非法/`CURRENT`/穿越格式/
  未知/非驻留 pin 均为 typed 409 `snapshot_mismatch`，没有 admission、
  load attempt 或默认代副作用。
- `exact_path` v2：必须显式提供非空 `snapshot_id`；缺失/空白 pin 在
  admission 前返回与默认路由相同的 400 `bad_request`；非空 pin 按字节
  字面匹配驻留生成代，前后空白不会被 trim，错误/非驻留 pin 为 409
  `snapshot_mismatch`（message 为 retained service 格式，与默认单快照的
  loaded snapshot message 兼容差异）。`exact_path` 自身仍严格非空、
  literal index-relative、不 glob/不正规化、一次 percent-decode，offset 与
  `cursor` 互斥，limit 在 exact 模式不 clamp（越界 400）。
- cursor 完全沿用既有 **stateless** `refs1:` v1/v2：不套 #194 history
  session/page token/single-use/seq CAS，不因 cursor 暗中选择另一代，也不
  在页间产生任何隐式 session/lease（`history_stats().active_sessions` 始终为
  0）。同一 cursor 可重放并返回同一页；只有显式 `pin_generation`/驻留请求
  保持非默认代驻留。
- 旧 A 页 `next_cursor` 在默认切到 B 后：未 pin 请求先选择默认 B，进入
  `v1_refs_in` 后因 cursor 绑定 snapshot A 与 B 不符而返回 409
  `snapshot_mismatch`；显式 pin B/C 也拒绝跨代；显式 pin A 仍在 A 上继续
  完整排序、evidence 与 byte/UTF-16 字段，不重复/不遗漏；B/C cursor 不能
  误消费 A cursor。默认回滚 B→A 后适用同一规则。未 pin 请求即使默认代已
  有 A/B 切换，也在排队前固定了 `PreparedRequest`，不会被后续默认 CAS
  改变。
- 继续保留默认路由既有行为：未知 query 参数在 legacy 模式忽略、exact
  模式严格白名单/去重/percent+UTF-8 校验；legacy `limit` clamp
  `1..=1000`，offset 上限与 `cursor`+`offset` 400，未知 symbol 404，
  wrong symbol/origin/path/generation cursor 错误与 partial/排序/byte/
  UTF-16 坐标原样；旧索引缺少 materialized postings 的 `exact_path` 仍为
  typed 409 `refs_exact_path_unavailable`（含 rebuild/new output directory
  指引，不隐式重建/回退扫描/写入）。

## 所有权、admission 与 HTTP 生命周期

- 选择发生在 admission 之前；`PreparedRequest` 的固定代 pool ownership
  覆盖排队、checkout/执行、JSON 序列化与 HTTP response body 生命周期。
  既有 #188 bounded admission、queue 满/超时 typed 503 busy、per-generation
  SQLite checkout 与无空闲连接 capacity failure 全部沿用；opt-in 的
  `NoIdleConnection → 503 busy`（retryable + `retry-after: 1`）继承 #191
  兼容差异（默认单快照 route 为 500 `internal`）。
- 成功响应复用 `owned_json_response`（16 KiB 分块 streaming + 既有
  `Content-Length`，与默认 refs 及 #191 相同；不使用 #194 history 的
  chunked framing），`RetainedResponse` ownership guard 存在 response body
  stream 内。正常完整读取、HEAD（本路由为显式 405，不进入 handler，故不
  持有 ownership）、客户端 RST/断开、取消/未 poll 直接 drop Response 都会
  只在 body/guard drop 时释放 ownership。
- 外部/A response body 仍被持有时：A 非默认代不能 `release_resident`，
  C 因容量满不能 `pin_generation`，但 B 仍可独立读取；A body 正常 drain、
  直接 Response 丢弃或真实 TCP zero-linger RST 后最后一个 holder 释放，
  A 可释放且 C 可显式装载并读取。refs 页间无额外隐式 session/lease；只有
  显式 resident pin/default 与当前 response body 持有。
- 不写 `CURRENT`、manifest、content packs、segments 或主 SQLite 文件；
  不读 `CURRENT`、不跟随 live `HEAD`/dirty worktree/untracked 文件。

## HTTP 路由与 typed error 映射/兼容差异

- `GET /api/v1/refs` 保持默认路由显式的 **HEAD 405 + `Allow: GET`**、空
  body、无 `Content-Type`、零 admission/零 query work；POST/PUT/DELETE/
  PATCH 为 405；未挂载路由（health/search 等）仍为 Axum 404，不伪装成功。
- 错误正文保持既有 API v1 closed envelope `{error, code, retryable}`（仅
  `busy` 为 `retryable: true` 并带 `retry-after: 1`）；所有 code 均属于既
  有 `error.schema.json` enum。

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| query 解析/legacy/exact_path 校验失败 | 400 | `bad_request` | 与默认 refs 路由逐字节一致 |
| legacy 未知 symbol / 其他 404 | 404 | `not_found` | 既有构造器错误原样保留 |
| cursor snapshot 跨代/错误 pin | 409 | `snapshot_mismatch` | 既有 stateless cursor 检查原样保留 |
| exact_path 旧索引缺 postings | 409 | `refs_exact_path_unavailable` | 与默认同 message/rebuild 指引；不重建/不写 |
| 响应过大/文件内容不可用/内部错误 | 413/409/500 | `response_too_large` / `file_content_unavailable` / `internal` | `RetainedServiceError::Query` 映射回既有 code |
| 显式 pin 非驻留/空/空白/`CURRENT`/穿越/非法（legacy）或非空错误 pin（exact） | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异） |
| 未初始化内存默认代（无 pin legacy） | 503 | `busy` | retryable=true；需显式 `initialize_default` |
| admission 队列满或超时、无空闲 SQLite connection | 503 | `busy` | retryable=true + `retry-after: 1`；no-idle 继承 #191 503 vs 默认 500 兼容差异 |
| queue closed/worker panic/serialization/generation mismatch 等 | 500 | `internal` | sanitized，不泄漏 root/token/内部路径 |

默认 `serve()`/单快照 router 的 refs 语义、OpenAPI/公开 schema 与索引格式
完全未改；本票不宣称生产热切换或全路由 retained 支持。

## 真实测试与范围

`crates/xref-server/tests/retained_http_refs.rs`（4 项，真实 Git A/B/C
固定 commit、每个 generation 真实两次 `import_scip` 两 origin、raw Git blob
+ raw SQLite oracle、real TCP、单代默认 HTTP 同代逐字节对拍、确定性队列/
body gate、zero-linger RST、fingerprint 校验）：

- 固定代/分页/对照：真实 Git A/B/C + `scip-a`/`scip-b` 两个 origin，两个
  同名不同 symbol id 的 `shared_target`（`symbols.name` 相同但 key/id
  不同）以及两 origin 在同一 byte span 重叠 refs；多路径含空格、中文、
  `+`/`%`、NFC 与 NFD。raw Git blob 验证 token bytes/UTF-16 line/
  character，raw SQLite 验证实际 refs/symbol_locations/coverage 及每个
  generation 的完整期望引用列表；legacy full/limit pages、origin 过滤、
  exact_path v2 逐路径 literal 匹配、NFC/NFD 别名不匹配、complete 响应
  均与单代默认 HTTP 同代逐字节一致；同显示名不同身份不混淆。
- stateless cursor/切换/负控：A 首/续页与 exact v2 cursor 在默认 A→B、
  回滚 B→A 后仅显式 A 继续；B/C 不消费 A cursor，B cursor 在 A/default
  被拒；同 cursor 重放返回相同页且零 history session；v1/v2 互用、wrong
  symbol/origin/path/generation、cursor+offset、valid offset、legacy limit
  clamp、exact limit 严格、未知/重复 query、malformed percent、相对/绝对/
  穿越/exact_path 校验负控与默认路由对拍；空/空白/`CURRENT`/穿越/非驻留 pin
  409 且零 admission/零 load；C 未驻留 typed 失败；capacity 拒绝；
  `exact_path` 旧索引缺 postings（分别缺 `ref_origin_occurrence_keys` 或
  `ref_occurrence_keys`）typed 409、legacy 与另一模式仍可用、无隐式重建
  （表/meta 仍缺失、CURRENT/索引指纹不变）；HEAD 405+Allow GET 与 POST/
  PUT/DELETE/PATCH 405 零 admission、旧 #191/#194 router `refs` 仍 404、
  新 router 保留 file/history 路径。
- admission/ownership：单 worker holder 阻塞时真实 TCP refs 请求在
  admission 前准备默认 A 后排队，默认切 B 后仍返回 A；队列饱和 503 busy
  retryable；显式 A checkout 占用唯一连接时 pinned A typed 503 busy 不抢占
  而 B 可读，释放后恢复；确定性 body gate 第一帧前挂起 A response 时
  admission worker 已空闲、B 可读、A 不能 release、C 容量满不可 load、
  HEAD 405 零 admission；额外 direct Router 未 poll Response 也保持 A
  ownership，drop 后 gate 仍持有；gate 恢复正常 drain 后 A 释放、C 可
  load/读取；真实 TCP zero-linger RST 后 A 释放、C 可 load；全程
  `history_stats` active/pending 为 0、CURRENT/索引主文件指纹不变。
- partial/旧布局补充：真实 Git+SCIP 密集 untargeted rows 触发 ref-row 预算
  partial evidence，保留 `evidence_partial`/`primary_is_final`/
  `untargeted_origins`/`partial_reason`/`evidence_budget_reached` 与默认 HTTP
  同代逐字节 parity（legacy/origin/exact_path）；旧布局两种缺 posting 表
  正向/负向 parity、不写不重建。
- 现有 #191/#194 service/HTTP 测试、默认 `api_v1`/refs 测试及 Python
  package schema gate 保持不变；CI 覆盖 Linux/Windows/macOS 与 package
  schema gate；CI 取消不称 green。
