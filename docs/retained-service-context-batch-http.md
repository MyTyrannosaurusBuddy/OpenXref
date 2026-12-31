# Opt-in retained 固定代 context batch HTTP 适配（#248 / #34）

`crates/xref-server/src/retained_http.rs` 在 #246 的二十七条 retained 读路由
基础上新增四个显式 opt-in 构造器，挂载既有固定快照显式 pin context batch
路由 `POST /api/v1/context`（#132/#183/#186/#187/#189，docs/api-v1 §8）：

- `retained_..._search_ast_context_batch_router(Arc<RetainedService>, old_generation, new_generation)`：
  默认 5000ms search deadline、`DEFAULT_AST_PLANNER_BUDGET`，context 批次固定
  5000ms deadline 从实际 worker 执行开始计时（不采用 search deadline）。
- `..._context_batch_router_with_deadline(..., Duration)`：同二十八条路由，显式
  配置 search deadline；context 仍固定 5000ms worker-start deadline。
- `..._context_batch_router_with_deadline_and_budget(..., Duration, AstPlannerBudget)`：
  测试/embedding 用 search deadline + AST planner budget 显式配置；context
  仍固定 5000ms。
- `..._context_batch_router_with_context_deadline(..., Instant)`：测试/embedding
  用绝对 deadline 注入（可传已过期 `Instant`）到共享
  `v1_context_in_with_deadline`，从不暴露为 request 参数或 request budget；
  默认构造器始终使用 worker 执行开始后的固定 5000ms。

全部旧 49 个 public constructors 的 path set 完全不变（其中
`/api/v1/context` 保持 404），固定 old/new pair、既有 search deadline 与
planner budget 语义、既有 27 条路由和默认 `serve()`/`AppState`/CLI/MCP/Web/
OpenAPI/索引/SQLite/管理/GC/部署均未改。新构造器只额外挂载
`.route("/api/v1/context", post(retained_v1_context))`，显式 opt-in/local trusted。

- **共享解析与错误优先级**：从默认 `v1_context` 提取
  `parse_context_request`（Content-Type 先判 application/json 大小写/参数 415、
  Content-Length >262144 预拒 413、实际/流式读取 cap 262144、5s total body
  read 400 timeout、JSON 闭集、legacy refs vs exact_path item-local schema、
  显式非空 snapshot_id、items 1..16）供默认路由和 retained handler 共用；旧
  默认 handler 行为字面不变。解析在 admission 之前完成，不占 worker permit、
  不 pin/不持 pool lease、不读 source，错误返回共享 typed envelope 且零 admission。
- **必须显式 pin / capture-before-admission**：解析后按原始字面
  `snapshot_id` 一次 `Pinned` 捕获 resident generation，绝不回落 default、不读
  CURRENT/HEAD/cwd、不 cold-load；missing/empty/whitespace pin 由共享解析层 400；
  padded/unknown/nonresident 在 admission 前 typed 409 `snapshot_mismatch`。
  整个批次只经一次 `prepare_request` -> `execute_prepared` adapter
  admission/worker/checkout/lease；重启/切换 default 不会改变已捕获或已排队
  请求的代，也不存在 context session/registry。
- **直接复用 service/handler**：新增
  `RetainedService::context_batch_json(selector, p, Option<Instant>)`，在
  worker 内计算 `Instant::now()+5000ms`（或使用显式已注入 Instant）并调用共享
  `pub(crate) v1_context_in_with_deadline(searcher, p, deadline)`；四类
  file/xref/refs(legacy + exact_path)/relationships item、成功包络/typed
  item errors、顺序/长度、限额 skip、2MiB cumulative response、8MiB actual
  source read budget、16 items、5s batch deadline、response_bytes/work
  accounting 与 partial_reason/limit_status 完全复用，不重新实现 item 或 budget，
  不新增 kind/远程读取/缓存/自动分页/retry；deadline 为 200 typed partial
  （HTTP 200 typed partial，limit=5000ms）而非顶层 504。
- **HTTP 语义/ownership**：POST 返回既有 `owned_json_response`，持有
  `RetainedResponse` pool/lease 至 body 真正 drop；drain、直接未 poll drop、
  客户端 zero-linger RST 释放；`release_resident` 在 body/未完成排队持有期间
  为 `PoolStillReferenced`，容量满时新 pin 为 `CapacityExceeded`，其它 resident
  代正常。无 pin fallback；错 pin/队列饱和/queue timeout/no-idle 保留
  409/503 `busy` + `Retry-After: 1`；非 POST（含 GET/HEAD）405，旧构造器 404。
- **真实测试**：`crates/xref-server/tests/retained_http_context_batch.rs`（4 项）：
  真实 Git A/B/C + 两 origin SCIP + 真实 refs/SQLite/raw blob、A 固定 while
  CURRENT=C/live dirty、A/B 与默认 HTTP 同 pin 字节/status/content-type/
  response_bytes 对拍、逐 item 与既有 GET 对拍、文件/xref/legacy refs/
  exact_path refs/relationships/失败 sibling/Unicode UTF-16/特殊+NFC+NFD
  路径/refs cursor；旧 49 构造器 context 404/新 28 路由/405；请求级校验
  Content-Type、262144/262145、chunked oversize、malformed/duplicate/unknown/
  17 items、错/空/空白/padded/未知/非驻留 pin 零 admission、慢 body 5s timeout
  零 worker；密集 output/work cap + 待处理 skipped items；search deadline 零
  不影响 context，注入过期 context deadline 仍 HTTP 200 typed partial，错 pin
  仍 409；真实 TCP body gate 首帧持 lease、default switch、HEAD 405、direct
  drop、RST 释放；队列饱和/timeout/queued RST/外部 checkout no-idle/慢 body
  不占 worker、B 正常、零 history session、index/CURRENT/Git 只读指纹。
- 复现：`cargo test --locked -p xref-server --test retained_http_context_batch`；
  全仓 fmt/clippy/CI 见交付评论。限制：仅显式例化 library Router，不启用默认
  serve/AppState/CLI/MCP/Web/OpenAPI、不声明热切换/GC/删除/部署/H2C/remote
  routing；不新增已运行 worker cooperative cancel，deadline 后由既有执行边界释放。
