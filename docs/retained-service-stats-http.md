# Opt-in retained 固定代 stats HTTP 适配（#250 / #34）

`crates/xref-server/src/retained_http.rs` 在 #248 的二十八条 retained 读路由
（含 `POST /api/v1/context`）基础上新增两个显式 opt-in 构造器，挂载既有固定快照
`GET /api/v1/stats` 路由（#195）：

- `retained_..._search_ast_context_batch_stats_router(Arc<RetainedService>, old_generation, new_generation)`：
  默认 5000ms search deadline / `DEFAULT_AST_PLANNER_BUDGET` / 固定 5000ms
  context deadline；新增第 29 条 stats 路由。
- `..._stats_router_with_deadline(..., Duration)`：同二十九条路由，显式配置
  search deadline（只影响 search/AST search，stats 与 context 不采用该 deadline）。

全部旧 53 个 public constructors 的 path set 完全不变（`/api/v1/stats` 保持
404）；固定 old/new pair、既有 28 条路由、默认 `serve()`/`AppState`/CLI/MCP/
Web/OpenAPI/schema/索引格式/管理/GC/部署均未改。新构造器只额外挂载
`.route("/api/v1/stats", get(retained_v1_stats))`。

- **共享解析与错误优先级**：retained handler 直接使用共享 `V1Stats` +
  `ApiQuery<V1Stats>`；unknown query 参数按既有行为忽略，duplicate
  `snapshot_id` 由共享提取器 400 `bad_request`，percent/UTF-8 解码与空/纯空白/
  padded pin 错误形态逐项与 standalone stats 对拍，不另创 contract。
- **optional pin discovery / 显式 pin**：missing pin 在 admission 前通过
  `RequestGenerationSelector::Default` 一次性捕获 service 当前 resident default；
  显式 pin 原字面构造 `Pinned` 并只在 resident 中查找（不 trim、不隐式回落、
  不 cold-load、不读 CURRENT/HEAD/cwd）；empty/whitespace/unknown/nonresident/
  `CURRENT` pin 在 admission 前 typed 409 `snapshot_mismatch`。
- **直接复用 service/handler**：新增
  `RetainedService::stats_json(selector, V1Stats)`，经既有
  `prepare_request` -> `execute_prepared` admission/worker/checkout/lease 路径，
  worker 内直接调用共享 `v1_stats_in(searcher, p)`；不新增第二套 SQL、聚合、
  排序或统计缓存，不跨代聚合，不套用全文 search deadline 或 context budget。
- **HTTP 语义/ownership**：GET 返回既有 `owned_json_response` 并持有
  `RetainedResponse` pool/lease 至 body 真正 drop；drain、直接未 poll drop、
  zero-linger RST 均释放。HEAD 使用 axum 默认 GET fallback，与 standalone 一样
  返回相同 `Content-Type`/`Content-Length` 与空 body，错误 HEAD 同样 bodyless，
  不泄漏 lease；非 GET/HEAD 方法 405；队列饱和/timeout/no-idle 保留 503 `busy`
  + `Retry-After: 1`。
- **真实 fixture/oracle**：`crates/xref-server/tests/retained_http_stats.rs`
  使用真实 Git A/B/C blobs、真实 SCIP 两 origin 覆盖（含 `covered`/`failed`、
  overlap、skipped out-of-snapshot 文档、uncovered、L0/L1 文件）与真实 SQLite
  表/manifest import 元数据构建独立 oracle（逐 blob 核对 blake3/size、raw SQL
  counts/group by/distinct coverage），不读取 payload 自证；A resident 时
  CURRENT=B 且工作树 dirty，验证 default discovery/显式 A/B/C pin、精确字节与
  同 pin standalone HTTP 对拍、query/HEAD/错误/pin 优先级、旧 53 构造器 stats
  404、零 search deadline 不影响 stats、真实 TCP 首帧 body gate/HEAD/direct
  drop/RST ownership、queue saturation/timeout/queued RST/no-idle，以及零
  history session/零索引与 Git 写入/租约释放。
- **复现**：`cargo test --locked -p xref-server --test retained_http_stats`；限制：
  仅显式例化 library Router，不启用默认 serve/热切换/GC/删除/部署。
