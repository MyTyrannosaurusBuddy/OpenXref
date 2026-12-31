# Opt-in retained 固定代符号导航 HTTP 适配（#201 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有六条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`）之外挂载既有符号导航
`GET /api/v1/symbols`：

- `retained_file_xref_history_refs_blame_search_symbols_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；symbols 无搜索期限）。
- `retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一七条路由，显式配置 search 执行期 deadline（用于对照/零 deadline 注入）；
  symbols 行为不受该 deadline 影响。

既有六个构造器（`#191` file/xref、`#194` +file-history-pages、`#196` +refs、
`#198` +blame、`#200` +search 默认/显式 deadline 两个构造器）保持原路径集
不变（`symbols` 仍 404），其签名/路由集/默认与显式 deadline 行为兼容；不修改
默认 `serve()`、`AppState`、默认 Router、CLI/MCP/Web、OpenAPI/公开 schema、
索引格式、热切换管理、GC、自动激活或既有 `symbols/name-prefix`、
`symbols/location`、`symbols/name-substring`、`symbols/name-qualified`
等特殊路由；不新增 graph、AST/context 或管理接口。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `ApiQuery<V1Symbols>`、`ApiQuery` 错误 envelope、
  `v1_symbols_in` 与底层 `Store::search_symbols`；未重写候选 SQL、symbol ID、
  代表位置、KIND/ROLE、上限 clamp、offset/`next_offset`、错误优先级或
  UTF-16/byte 坐标。
- **无 pin 兼容**：`snapshot_id` 未出现时选择
  `RequestGenerationSelector::Default`，在 admission 前捕获当前内存 default
  pool ownership；单代/切换 default 后同代 payload、status、Content-Type、
  Content-Length 与默认单代 HTTP 逐字节一致。retained service 未初始化
  default 时，无 pin symbols 返回 typed 503 `busy`（`retryable=true`，
  `Retry-After: 1`，继承 #200），不冷加载、不读 `CURRENT`、不回落驻留代；
  显式 pin 仍可工作。
- **严格 pin**：`snapshot_id` 出现时把一次解码后的原样字节作为
  `Pinned(raw)`（不 trim），只选择已驻留固定代；空/空白/非法/未知/非驻留/
  `CURRENT`/穿越路径均返回 409 `snapshot_mismatch`（不进入 admission、不
  cold-load、不回落默认、不读 `CURRENT`）。pin 校验先于 `origin`/`role`/
  `offset` 等 query 验证，保留默认 `check_snapshot` 的 error precedence。
  默认单快照 `v1_symbols_in` 同样不 trim pin；padded pin 两边均为 409。
- **查询与返回保持默认语义**（`docs/api-v1.md` §7）：
  - `name` 必填；子串匹配，精确名优先，其次按长度、name、`symbols.id` 排序
    （SQL `(name = ?) DESC, length(name), name, id`）；空 `name=` 合法按空子串
    返回首屏，未见名称/无命中返回空 `symbols` + `complete=true`。
  - `role?` 仅为 `definition` / `declaration`；其他值 400。无 role 时每个
    symbol 只返回一个代表位置（definition 优先）；显式 role 在对应位置中
    选代表位置，缺少该 role 的 symbol 不出现。
  - `limit` 默认 50，clamp `1..=500`；`offset` 合法 `0..=10000`（超过 400
    `bad_request`，不静默 clamp）；分页无状态，不保存 cursor/session。
    `next_offset` 为下一页起始 offset；到达 offset 硬上限时 `complete=false`
    且 `next_offset=null`。
  - `origin` 即使空值也按既有行为返回 400 `bad_request`（不是 filter，不能
    静默忽略）；未知普通 query 参数（`future`、`path`、`root`、`repo`、
    `commit`、预算/`deadline_ms` 等）按默认行为忽略，不引入路径/root 探测或
    固定 index 越界；缺失/非法/重复 known 参数、负数/溢出 numeric 等返回
    400 `bad_request`，status/code/message/字节与默认单代 HTTP 对齐。
  - 成功响应闭集字段：`snapshot_id`、`symbols[]`（`symbol_id`、`name`、
    `kind`、`path`、`role`、`start_byte`、`end_byte` 0-based byte 与
    `start_line`/`start_character`/`end_line`/`end_character` 0-based
    UTF-16）、`next_offset`、`complete`。success 复用 `owned_json_response`
    （16 KiB 分块 streaming + `Content-Length`），同代字节与默认 HTTP 一致。
- **跨代 identity 与 pin 贯穿**：`symbol_id` 是生成时 SQLite 整数身份，
  **仅在同一 generation/pin 下有意义**；相同整数在不同代可能对应不同
  name/kind/path/role，不能暗示跨代相同身份，也不要求 SQLite ID 在 A/B 自然
  复用。默认从 A 切 B 后：无 pin 每页只代表该次请求当下捕获的 default；固定
  A 分页/续页必须显式携带 A pin；固定 A 的 `symbol_id` 传给已验
  `/api/v1/refs`、`/api/v1/xref` 时也必须携带同一 A pin，才能取得 A 的真实
  引用/位置证据。文档示例：

  ```
  GET /api/v1/symbols?name=shared&role=definition&snapshot_id=<genA>&limit=50
  -> symbols[0].symbol_id = <idA>, symbols[0].path/start_line/start_character = ...
  GET /api/v1/refs?symbol_id=<idA>&snapshot_id=<genA>&limit=100
  GET /api/v1/xref?path=<path>&line=<start_line>&character=<start_character>&snapshot_id=<genA>
  ```

  无 pin 不承诺跨 default 切换的分页/identity 一致性。

## 准入、ownership 与只读

- 选择发生在 admission 之前：`PreparedRequest` 在进入 #188 bounded
  admission 前固定 selected generation pool ownership，覆盖排队、checkout、
  SQLite symbol/position 查询、文件读取/JSON 序列化与 HTTP body 生命周期；
  调用方在取得默认/驻留代后切换 default 或释放其他代不会改变已入队/执行中
  的请求结果。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接/无 default → 503 `busy` `retryable=true` +
  `retry-after: 1`（no-idle 503 vs 默认 AppState 500 继承 #191 opt-in
  差异）。客户端在 queued 阶段真实 TCP zero-linger RST 会清理 waiter
  (`queue_cancelled_total` 计数) 且不启动 blocking work/executions；排队
  超过 `queue_timeout` 返回 503 `busy` 且不增加 execution。
- `RetainedResponse` ownership guard 存在于 response body stream 内：正常
  完整 drain、HEAD（GET fallback 后 body 剥离）、直接 Router 未 poll
  Response drop、真实 TCP zero-linger RST 均只在 body/guard drop 时释放；
  A body 持有时 B 可读、A 不能 release（`PoolStillReferenced`）、C 容量拒绝；
  drain/RST/drop 后释放、A 可 `release_resident`、C 可 `pin_generation`/读取。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments；
  Git fixture 工作树/`.git`/对象库指纹保持不变；不创建 history session。
- `GET /api/v1/symbols` 注册为 axum `get()`，HEAD 走默认 GET-only fallback
  （同 status/Content-Type/Content-Length、空 body），POST/PUT/DELETE/PATCH/
  OPTIONS 为 405；只在显式构造器挂载，未挂载路径 404。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺失/畸形/重复 query、非法 role、空/非空 origin、offset>10000、limit/offset 类型错误 | 400 | `bad_request` | 与默认单代 HTTP 同 status/code/message/字节 |
| symbol 代表位置的文件内容缺失/读取错误 | 404/409 | `not_found` / `file_content_unavailable` | 沿用既有 `source_read_api_error` 映射 |
| 显式 pin 空/非法/未知/非驻留/CURRENT/穿越 | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异） |
| 无空闲连接、队列满/超时、未初始化 default | 503 | `busy` | `retryable=true` + `retry-after: 1`；no-idle 503 vs 默认 500 继承 #191 |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；`symbols` 本身不受 search
execution deadline 影响，`..._with_deadline(ZERO)` 仅使同一路由集的
`GET /api/v1/search` 返回 typed 504 `search_deadline_exceeded`，symbols
仍正常 200。

## 真实测试与范围

`crates/xref-server/tests/retained_http_symbols.rs`（4 项，真实 Git A/B/C
+ dirty/untracked 尾部、独立 raw `git show <commit>:<path>` blob + SQLite
`symbols`/`symbol_locations`/`files` 查询 oracle、默认单代 HTTP 同代逐字节
parity、real TCP、确定性 admission/checkout/body gate、zero-linger RST、
CURRENT tombstone 与 index/Git 指纹）：

- **固定代/oracle/分页/路由/chain**：A/B 两驻留代含同名不同 kind/file
  （`shared` function/variable/多文件、`duplicate_name` 两文件、
  `only_decl`/`only_def` 单 role）、definition+declaration 代表位置、
  Unicode/emoji 前缀+CRLF（`unicode_needle` 验证 0-based UTF-16 与 byte 切回
  Git blob）、505 个 `many_sym_` 验证默认 limit=50/clamp limit=0→1/
  limit=999→500/offset=500 末页、`page_target_` 多页/`offset=10000` 空尾页、
  空 `name=` 与非匹配 no-hit；每项同默认 HTTP 逐字节并提出独立 SQLite+Git
  oracle（name/id/path/role/kind/byte/UTF-16 与排序）；未知/恶意参数（含
  `deadline_ms`）同字节忽略；缺失/非法/重复/origin 空与非空/role/offset
  错误与默认单代字节 parity；pin 空/非法/非驻留/CURRENT/穿越 409 零
  admission/零 cold-load、error precedence 先于 query 错误；旧 6 个构造器
  symbols 404、新构造器保留六旧路由并挂 symbols；HEAD success/error
  fallback、其他方法 405、未挂载 404；CURRENT tombstone 不读不写、dirty/C
  marker 不可见、A/B SQLite 同整数 id 身份不同、default A→B 后 pinned A
  续页与 B 无 pin 续页不同、显式 A pin 贯穿 symbols→refs/xref（同 A id+
  B pin 得到 B 作用域证据而非 A 证据）；索引/Git 指纹不变。
- **deadline/构造器兼容/no-default**：新默认构造器 symbols 与默认单代同代
  parity/search 正常；新 `_with_deadline(ZERO)` search 504、symbols 200、
  slot/permit/checkout/lease 回收、search_cancelled=0；旧 search 默认/显式
  deadline 构造器保留 symbols 404 且各自 search 200/504；坏 pin precedence
  公共 409 零 admission；无 default 服务 no-pin 503 busy Retry-After 1 零
  admission/cold-load，显式 pin 200。
- **admission/checkout/queued RST/queue timeout**：单 worker holder 占满时
  无 pin default A symbols 请求真实 TCP 排队并在 admission 前捕获 A；default
  切 B 后释放仍返回 A；新无 pin 返回 B；显式 pin A 返回 A；队列饱和 503
  busy Retry-After 1 零额外 execution；A 外部 checkout 占唯一连接时 pinned A
  503 busy 不抢占而 B 可读、释放恢复；真实 TCP zero-linger queued RST
  清理 waiter 且 executions_started 不增；短 queue_timeout 150ms 真实 503
  busy Retry-After 1、queue_timeouts=1、零额外 execution；holder 释放后 B
  可读。
- **body gate/HEAD/direct drop/RST**：首帧 gate 挂起时 worker 已空闲
  （in_flight/executing=0、available_permits=1）、default A→B 可切、B 可读、
  A `PoolStillReferenced`、C CapacityExceeded；HEAD 200 同 content-length
  空 body 且仍由 held GET 持有 A；gate drain 字节一致、A release 后可
  `pin_generation(C)` 并读取 C oracle；直接 Router 未 poll Response drop 后
  才释放 A；zero-linger RST 命中 gate 后 A release、C load/读；全程
  history active/pending=0、CURRENT/index/Git 指纹不变。
- 未声称生产热切换、部署、自动 GC、特殊 symbols 路由、AST/context 或全路由
  支持；既有 default serve/AppState/CLI/MCP/Web/OpenAPI/schema/索引格式未改。
