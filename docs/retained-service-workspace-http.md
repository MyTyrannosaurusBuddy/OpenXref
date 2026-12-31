# Opt-in retained 固定代 workspace HTTP 适配（#252 / #34）

`crates/xref-server/src/retained_http.rs` 在 #250 的二十九条 retained 路由
（含 `GET /api/v1/stats`）基础上新增两个显式 opt-in 构造器，挂载既有固定快照
`GET /api/v1/workspace` 路由（#190/#192）：

- `retained_..._search_ast_context_batch_stats_workspace_router(Arc<RetainedService>, old_generation, new_generation)`：
  默认 5000ms search deadline / `DEFAULT_AST_PLANNER_BUDGET` / 固定 5000ms
  context deadline；新增第 30 条 workspace 路由。
- `..._stats_workspace_router_with_deadline(..., Duration)`：同三十条路由，
  显式配置 search deadline（只影响 search/AST search，workspace/stats/context
  不采用该 deadline）。

全部旧 55 个 public constructors（#250 前的 53 个加上 #250 的两个 stats
构造器）的 path set 完全不变（`/api/v1/workspace` 保持 404）；固定 old/new
pair、既有 29 条路由、默认 `serve()`/`AppState`/CLI/MCP/Web/OpenAPI/schema/
索引格式/管理/GC/部署均未改。新构造器只额外挂载
`.route("/api/v1/workspace", get(retained_v1_workspace))`。

- **共享解析与错误优先级**：retained handler 直接使用共享 `V1Workspace` +
  `ApiQuery<V1Workspace>`；unknown query 参数按既有行为忽略，duplicate
  `snapshot_id` 由共享提取器 400 `bad_request`，percent/UTF-8 解码与空/纯空白/
  padded pin 错误形态逐项与 standalone workspace 对拍，不另创 contract。
- **optional pin discovery / 显式 pin**：missing pin 在 admission 前通过
  `RequestGenerationSelector::Default` 一次性捕获 service 当前 resident default；
  显式 pin 原字面构造 `Pinned` 并只在 resident 中查找（不 trim、不隐式回落、
  不 cold-load、不读 CURRENT/HEAD/cwd）；empty/whitespace/unknown/nonresident/
  `CURRENT` pin 在 admission 前 typed 409 `snapshot_mismatch`。
- **直接复用 service/handler**：新增
  `RetainedService::workspace_json(selector, V1Workspace)`，经既有
  `prepare_request` -> `execute_prepared` admission/worker/checkout/lease 路径，
  worker 内直接调用共享 `v1_workspace_in(searcher, p)`；不新增第二套 workspace
  解析、provenance 归一化、live Git 查询或来源猜测，不跨代聚合，不套用全文
  search deadline 或 context budget。
- **HTTP 语义/ownership**：GET 返回既有 `owned_json_response` 并持有
  `RetainedResponse` pool/lease 至 body 真正 drop；drain、直接未 poll drop、
  zero-linger RST 均释放。HEAD 使用 axum 默认 GET fallback，与 standalone 一样
  返回相同 `Content-Type`/`Content-Length` 与空 body，错误 HEAD 同样 bodyless，
  不泄漏 lease；非 GET/HEAD 方法 405；队列饱和/timeout/no-idle 保留 503 `busy`
  + `Retry-After: 1`。
- **响应形状**：精确六字段
  `snapshot_id,generation,repositories,selection,source_revision,runtime_build`；
  复用 #190/#192 已验 normalizer/loader：捕获期 clean/dirty/observed_head/commit、
  声明 local override 不冒充真实 revision、selection subset/mount/count、同名
  不同 mount、legacy unknown/unsupported 和已加载畸形 metadata 降级；runtime_build
  为当前执行 binary 而非 corpus。
- **真实 fixture/oracle**：`crates/xref-server/tests/retained_http_workspace.rs`
  使用真实多 mount Git A/B/C（A 三 mount clean、local override + 同名不同 mount；
  B mount-one captured dirty 含 modified/untracked、mount-two clean 新 commit；
  C 显式 `selected_mounts=[mount-one,mount-three]` 子集且 mount-three 新 commit），
  另有真实单 Git-root clean/dirty A/B 控制与 live HEAD/CURRENT 变化控制；独立
  oracle 从固定 raw Git HEAD/tree/blob、真实 manifest 与 SQLite captured
  paths/counts 生成（逐 blob 核对 blake3/size、source_fingerprint 重算），
  不读取 payload 自证。覆盖 default discovery/显式 A/B/C pin、错/空/重复/
  percent/UTF-8 pin 与 standalone HTTP 逐项对拍、旧 55 构造器 workspace 404、
  零 search deadline 不影响 workspace、真实 TCP 首帧 body gate/HEAD/direct
  drop/RST ownership、queue saturation/timeout/queued RST/no-idle、legacy/
  unsupported/malformed 可加载降级（loader 实际接受后才断言 fallback）、
  零 history session/零索引与 Git 写入/租约释放。
- **复现**：`cargo test --locked -p xref-server --test retained_http_workspace`；
  限制：仅显式例化 library Router，不启用默认 serve/热切换/GC/删除/部署。
