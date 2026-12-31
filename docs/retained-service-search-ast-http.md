# Opt-in retained 固定代 text/path AST keyset HTTP 适配（#246 / #34）

`crates/xref-server/src/retained_http.rs` 在 #244 的二十六条 retained 读路由
基础上新增三个显式 opt-in 构造器，挂载既有固定快照 AST keyset 搜索路由
`GET /api/v1/search/ast`（#59/#71/#243，docs/api-v1 §3.1）：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router(Arc<RetainedService>, old_generation, new_generation)`：
  默认 `DEFAULT_AST_PLANNER_BUDGET` 与既有 5000ms worker 执行期 deadline。
- `..._search_ast_router_with_deadline(Arc<RetainedService>, old_generation, new_generation, Duration)`：
  同一二十七条路由，显式配置 worker 执行期 deadline（默认 planner budget；
  用于零 deadline 对照）。
- `..._search_ast_router_with_deadline_and_budget(Arc<RetainedService>, old_generation, new_generation, Duration, AstPlannerBudget)`：
  同一二十七条路由，显式配置可控 deadline 与 planner budget（测试/embedding
  注入；请求不能覆盖 budget/deadline）。

固定 old/new pair 语法校验、既有二十六条路由和全部旧 46 个 public constructor
（default 和显式 deadline 共 46 个）path set 完全不变；旧构造器上
`/api/v1/search/ast` 仍 404。新默认构造器与 `_with_deadline` 调用
`_with_deadline_and_budget`，内部只挂载一条新 `.route("/api/v1/search/ast",
get(retained_v1_search_ast))`，不改默认 `serve()`/`AppState`/CLI/MCP/Web/
OpenAPI/索引/SQLite/管理/GC/部署。

- **固定代选择与 capture-before-admission**：无 `snapshot_id` 一次捕获
  service resident `Default` pool；有 pin 使用原始字面 `Pinned` resident 选择，
  空/空白/padded/未知/CURRENT/非驻留 pin 在 admission 前返回 typed 409
  `snapshot_mismatch`，不 trim、不读 CURRENT/HEAD/cwd、不 cold-load、不回落。
  默认代切换后已排队/已捕获请求仍读原代，新无 pin 请求读新默认；显式 pin
  始终读指定 resident 代。响应 body 持有捕获的 pool/reader lease 到 body 真正
  drop，期间 `release_resident` 为 `PoolStillReferenced`，容量满时新 pin 为
  `CapacityExceeded`，其它 resident 代仍可读；drain、直接未 poll drop、HEAD
  fallback、客户端 zero-linger RST 后释放。
- **直接复用现有 AST handler**：Router handler 只做 `ApiQuery<V1SearchAst>` +
  `selector_from_pin`，调用 `RetainedService::search_ast_json` ->
  `prepare_request` -> `execute_prepared` -> 现有 `v1_search_ast_in(searcher,
  p, ast_planner_budget, search_deadline)`；保持默认 AST query 提取/一次
  percent-form decode（unknown params 忽略，缺失/重复/非法 known 字段 400，
  `q` required、空/非法 AST 语法 400、`limit` default500 1..=500 不 clamp、
  opaque hex JSON cursor 256 KiB decoder 限制与 version/snapshot/query/plan
  binding），不新增独立 parser/evaluator/planner/cursor 编解码或 strict
  query whitelist。query/deadline 顺序与默认完全一致：错/缺/非法 pin 409
  先于 deadline 与解析；零 deadline 下合法 pin 的请求（含 oversized q）先得
  504 `search_deadline_exceeded`；正常期限 oversized q 400 `bad_request`。
- **budget/deadline 与错误映射**：planner 预算只由构造器配置；低
  `AstPlannerBudget` 产生真实 `full_scan=true`/`exhausted=true`/
  `truncated=true`/`complete=false`/`partial=true`/
  `partial_reason=candidate_planner_budget_exhausted` 与显式 cursor，且与
  默认单 pool `router_with_workers_and_ast_budget` 同预算响应逐字节对拍；
  exact-plan cursor 送到 degraded low-budget 返回 typed 409
  `cursor_plan_mismatch`（`query_error_response` 补充该既有 AST error code
  的 409 映射，原先是 500 internal 缺口）。其余错误保持既有映射：
  `invalid_cursor`/`unsupported_cursor_version` 400、`snapshot_mismatch`/
  `cursor_query_mismatch`/`cursor_plan_mismatch` 409、
  `search_deadline_exceeded` 504（无 `Retry-After`）、queue/no-idle/no-default
  503 `busy` + `Retry-After: 1`、500 `internal`。每次请求只经一次
  admission/worker/checkout/lease；错误/panic/deadline 均归还 permit、
  checkout 与 ownership。
- **HEAD/方法语义**：新 route 只用 `get(retained_v1_search_ast)`，HEAD 保持
  axum GET-only fallback（与默认 `/api/v1/search/ast` 相同 status/
  content-type/content-length、空 body，并真实运行 handler）；POST/PUT/
  DELETE/PATCH/OPTIONS 405；未知路径 404。
- **真实测试**：`crates/xref-server/tests/retained_http_search_ast.rs`（5 项）：
  1. `retained_http_search_ast_real_git_oracle_parity_routes_pins_and_readonly`：
     真实 Git A/B/C（B resident default、A 显式 pin、C 非驻留、live HEAD D+
     dirty/untracked、CURRENT 指向 C 但不被读取）与 raw `git ls-tree`/
     `cat-file blob` UTF-8/UTF-16 oracle；默认 HTTP 同代逐字节对拍（AND/OR/
     NOT/path-only/等价空白 q、emoji/CJK/CRLF/no-EOL/多行/重叠 `aa OR aaa`、
     `+`/`%2B` literal、>500 hits 620 行跨页 limit 1→2→500→500 改 limit 无漏重、
     invalid_cursor/unsupported_cursor_version/cursor_query_mismatch/错 pin
     cursor、4096/4097 quoted literal 边界、wrong pin 409 零 admission/零
     cold-load、HEAD fallback/405）；新 27 路由挂载、pair 语法错误、旧全部 46
     构造器 AST 404、owned pool/lease 与 index/CURRENT/Git 只读指纹。
  2. `retained_http_search_ast_zero_deadline_low_budget_and_query_errors`：
     默认 HTTP 同预算低 planner budget 对拍与退化 flags、cursor_plan_mismatch
     409、零 deadline 504 + 统计/permit/checkout 恢复、wrong pin+oversized q
     409 优先级与 valid pin+zero deadline oversized q 504、默认 HTTP query
     error 对拍、无 default -> 503 `busy` + `Retry-After: 1`、pinned 仍可读。
  3. `retained_http_search_ast_queue_saturation_timeout_queued_rst_and_no_idle`：
     单 worker 真实 TCP queued request 捕获 default A 后切 B 仍读 A（含 A cursor
     在新默认 B 上无 pin 409、显式 pin A 续页成功）；队列饱和/
     timeout 503 busy `Retry-After: 1` 零额外 execution；queued zero-linger RST
     只取消 waiter；no-idle checkout 503 后恢复、B 可读、只读指纹不变。
  4. `retained_http_search_ast_body_gate_head_direct_drop_and_rst_ownership_release`：
     确定性首帧 body gate 持有 A ownership（release `PoolStillReferenced`、C
     `CapacityExceeded`、B 可读、HEAD fallback 释放自身 guard、drain 后释放）、
     direct Router 未 poll Response drop 释放、zero-linger RST 释放。
  5. `retained_http_search_ast_real_10001_file_scan_cap_empty_partial_and_continuation`：
     真实 Git 10,001 tracked files（前 10,000 无匹配 + 最后 `zzzz.c` `int z;`），
     `q=z` 默认 HTTP 对拍得到 `files=[]` 空 partial、`partial=true`/
     `exhausted=false`/`complete=false`/`truncated=true`/`full_scan=true`/
     `partial_reason=ast_scan_file_limit_reached`/`candidate_files=10001`/
     `scanned_files=10000`/显式 cursor；仅显式带该 cursor 的续页返回
     `zzzz.c` `[4,5)` 与 UTF-16 `(0,4)→(0,5)`、`scanned_files=1`/`complete=true`/
     `next_cursor=null`，不透明续页且不把空 partial 当 no-hit。
- 复现：`cargo test --locked -p xref-server --test retained_http_search_ast -- --nocapture`；
  `cargo test --locked -p xref-server --lib search_ast -- --nocapture` 与既有
  `retained_http_search`/`retained_http_directory_history_pages` 回归。
- 限制：AST cursor 仍是无状态 hex JSON（非 server session），不新增 history
  session/persistence/TTL；不声明 remote routing/H2C 或默认 serve 启用；
  只增加 27th retained library constructor 及测试，不代表父子路线其它
  hot-switch/GC/删除/部署已验收。
