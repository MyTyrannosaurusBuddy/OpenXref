# 固定快照全文搜索客户端断连合作取消与 worker 回收（#179）

本票只针对 `GET /api/v1/search`：不改 CLI、MCP adapter、AST search、context/refs/
history、搜索语义/排序/预算、索引格式或生产配置；不访问私有 Android17、不重跑
#177。结论分为两部分：**可复用的合作取消 ownership 核心已实现并有确定性测试；
当前 HTTP/1 transport 无法确定区分完整断连与合法半关闭，生产路由按 typed
limitation 保持不绑定 ambiguous FIN drop。**

## 实现（合作取消核心）

- **per-request 取消 ownership**：`crates/xref-server/src/lib.rs`
  - `SearchCancelFlag` 为单请求 `Arc<AtomicBool>` 标记；`SearchCancelOnDrop`
    持有其 clone，仅在 handler future 真正被 drop 时置位（幂等）。
  - **早期取消边界（已准入/未开始）**：`run_with_prestart` 在取得 pooled
    lease 后、`ExecutionGuard::start`（`executions_started_total`/执行耗时）
    之前运行 `search_early_cancel_precheck`。它先保留既有合法 pin/limit/query
    结构验证（错 pin 409、非法 `sym:`/regex/path filter 400），再按固定优先级
    检查已过期 deadline（命中则走既有 started 504 路径）；仅当结构合法、
    deadline 未过期且 cancel flag 已置位时返回 `search_cancelled_before_start`
    （status 499 仅内部兜底，`search_cancelled_before_start_total += 1`），
    不启动候选规划/posting/扫描。query 语法解析/编译验证成本保留用于错误优先级。
  - `v1_search_in_with_deadline_and_cancel` / `full_search_json_with_deadline_and_cancel`
    将同一标记接入既有检查点：候选规划完成后（含空候选）、每个候选文件开始前、
    每次 regex match 迭代之间、最终排序后，以及结果坐标组装（`file_text` +
    UTF-8→UTF-16 行/列）的每个保留 hit 边界。
  - **明确 stop cause 与错误归因**：checkpoint 在首次实际判停时记录
    `SearchStopCause`（同一 checkpoint 固定优先级：已过期 wall deadline 优先于
    cancel flag；一旦记录不再被后续 flag 改变重写）。只有该 checkpoint 实际
    返回 true 且 stop cause 为 `Cancelled` 时，才把该 checkpoint 产生的
    `SearchDeadlineExceeded` 信号映射为 `SearchCancelled`；未发生 checkpoint
    判停的独立 `QueryError`/IO/internal 错误原样保留（预置 flag 不会把
    `sym:needle`/非法 regex 等 bad_request 改写为取消）。结果坐标组装循环沿用
    同一 deadline-before-cancel 优先级。取消错误内部标记为 `SearchCancelled`
    （`ApiError` 兼容 envelope `code=search_cancelled`，status 499 仅作内部兜底）。
  - 不调用 `abort` 终止运行中的 `spawn_blocking`；只在下一个实际合作检查点退出。
    候选 posting/单次 regex/单次 sort/单次读取本身不可抢占；若进入这些步骤，只能在
    进入后的下一个检查点退出，不承诺强制抢占或全路径即时终止。
  - 队列/lease 逻辑不变：继续走 #173 的 `AdmittedLease` Drop（先归还 pooled
    store，再释放 permit/`in_flight_now`），早期取消也走同一 lease 归还顺序，
    不提前归还连接或 permit；#56 正常 deadline 仍：连接超时/队列等待仍 503
    `busy` + `Retry-After: 1`，执行 deadline 仍 504 `search_deadline_exceeded`。
- **计量**：
  - 排队等待期 handler future 被 drop 仍只计入既有 `queue_cancelled_total`
    （以及 wait duration），不启动 blocking work。
  - 已开始执行后在合作检查点退出的取消单独计入 `AdmissionStats.
    search_cancelled_executions_total`（`/api/v1/health` 新字段，health schema
    同步）：不计入 `executions_succeeded_total/errored_total/panicked_total/
    finished_total`，不计 execution duration；正常/正常错误/other route 既有
    metrics 口径不变。仅保存计数与类型，不记录 query/source/path。
  - 已准入（`queue_acquired_total` 计入、持有 permit/lease）但执行尚未开始的
    早期取消单独计入 `AdmissionStats.search_cancelled_before_start_total`
    （health schema 同步）：不计入 started/finished/succeeded/errored/panicked、
    不计 execution duration、也不计入 `search_cancelled_executions_total`；
    早期取消仍递增既有的 `queue_acquired_total` 并释放 `in_flight_now`/permit。
  - `ExecutionGuard` 新增 `Cancelled` 分支仅递增 running-cancelled 计数并递减
    `active_jobs`；`AdmittedLease` store-before-permit 顺序不变。
  - prestart 返回错 pin/非法 query 等既有结构错误时，仍启动并结束一个
    errored execution（保持既有 409/400 的 started/errored/finished metrics 口径）；
    已过期 deadline 即使 flag 已置位也返回既有 started 504，不进入 early cancel。
- **测试注入仅 `#[cfg(test)]`**：
  - `search_disconnect_test_hook` 是按唯一测试 query 键控的 checkpoint gate，
    仅测试构建编译，不新增生产 debug endpoint/环境变量开关。
  - `/api/v1/test/search-cancel` 路由仅在 `#[cfg(test)]` 构建注册，用于在真实
    `axum::serve`/TCP 上诊断 transport 对 handler future 的 drop；生产
    `/api/v1/search` 始终使用未绑定取消标记的路径。

## 实测：真实 TCP 断连 vs 当前 HTTP/1 transport

测试使用真实 `tokio::net::TcpListener` + `axum::serve(listener, router)` +
真实 `TcpStream` 完整发送 `GET /api/v1/search?... HTTP/1.1` 请求；gate 确保
worker 已进入受控 checkpoint 后再关闭/半关闭 socket，不使用测试内 abort tokio
task 或 outer timeout 冒充断连。

测得当前依赖（axum 0.8.9 / hyper 1.13.1 HTTP/1 auto transport）行为：

1. **完整关闭连接（client drop，发送 FIN）**：transport 会 drop handler future；
   若生产路由把 handler drop 直接绑定取消，测试路由上会观察到取消标记置位、
   worker 在下一个 checkpoint 停止（`search_cancelled_executions_total += 1`）。
2. **半关闭（`shutdown(SHUT_WR)` 后客户端仍等待读响应）**：当前 transport 同样
   因 peer FIN drop handler future，测试路由上同样观察到取消标记置位。若把 handler
   drop 绑定生产取消，会错误取消仍合法等待响应的半关闭客户端。
3. TCP 层对端正常 close 与半关闭在服务端读侧都表现为 FIN；当前 transport 没有
   提供区分二者的 stream reset 信号。因此生产 `/api/v1/search` **没有**把
   handler drop 绑定为取消：真实 TCP 完整 close / 半关闭测试中生产路由的 cancellation
   计数保持 0、blocking worker 正常完成并回收（现有 finished/succeeded 口径），
   后续正常 file/search 请求真实返回。

**Typed limitation（机器可引用）**：
`transport_disconnect_observation_unavailable` — current
`axum::serve`/hyper HTTP/1 transport drops the handler future on any peer FIN
(including a valid half-close) and does not provide a deterministic
full-close/reset signal; binding cancellation to handler drop would violate
half-close semantics, so production `/api/v1/search` keeps existing behavior
and the cooperative cancellation core is armed only in deterministic tests
until a transport with an unambiguous cancel signal is adopted.

## 最小 transport 方案（未在本票实施，留 blocker 不扩大 scope）

推荐最小、低风险的后续路径，不修改现有 HTTP/1 默认语义：

1. **HTTP/2 stream reset**：在既有 loopback 语言/协议允许时，为 `serve` 增加
   显式 opt-in HTTP/2（h2c prior knowledge 或 TLS ALPN）；将 h2
   `RST_STREAM/CANCEL` 映射为 `SearchCancelOnDrop` 等价 guard。HTTP/2 reset 是
   按 stream 的确定性信号，不把半关闭 FIN 当取消；HTTP/1 客户端保持现状。
2. **显式客户端取消协议**（若不能采用 HTTP/2）：增加独立协议的 request id +
   cancel 消息（仅 loopback、需容量/权限边界、无生产 debug endpoint），由
   transport 层触发同一 `SearchCancelFlag`；不得用 FIN/peek/RST 猜测用户意图。
3. **不推荐**：直接以 peer FIN / `peek()==0` / handler-future drop 作为 HTTP/1
   取消信号（会把合法半关闭当取消）；或用全局替换 transport 的激进改造。若
   仅为修正 HTTP/1 半关闭响应交付问题，需单独评审 hyper `half_close` 配置与
   连接生命周期，不混入本票。
4. 采用上述任一方案后，只需把 transport 的确定性取消信号接到已实现的
   `SearchCancelOnDrop`/`SearchCancelFlag` 与 `/api/v1/search` 路由，并保留
   `search_cancelled_before_start_total` / `search_cancelled_executions_total`
   独立计量；不需要改动搜索算法与 lease 顺序。

## 测试覆盖（当前实际）

`crates/xref-server/src/lib.rs` unittest（`cargo test -p xref-server --lib tests:: -- --test-threads=1`）
新增/覆盖：

- `search_handler_future_drop_cancels_at_next_checkpoint_metrics_and_recovers_slot`：
  确定性 router/handler future drop（并非真实 TCP 断连证明）→ 下一个 checkpoint
  停止、`search_cancelled_executions_total=1`、success/error/panic/finished 全 0、
  active/in_flight/permits 回收、后续 file/search 正常且与本地 oracle 完全一致。
- `granted_but_not_started_cancel_uses_independent_metric_and_recovers`：
  cfg(test) prestart gate 在取得 permit/lease 后、`ExecutionGuard::start` 前
  阻塞；此时 health 显示 `queue_acquired_total=1`、`in_flight_now=1`、
  `available_permits=0`、`executing_now=0`、`executions_started_total=0`。
  drop handler future 后释放 gate → `search_cancelled_before_start_total=1`，
  started/finished/errored/succeeded/panicked/`search_cancelled_executions_total`
  全 0，lease/store/permit 回收，后续 file/search 正常。
- `search_cancel_attribution_preserves_validation_deadline_and_running_metrics`：
  预置 flag 下 `sym:needle`、非法 regex `/[/`、非法 path filter 仍为 400
  bad_request（各计 started/errored/finished），wrong pin 仍为 409（计
  started/errored/finished）；合法请求预置 flag 走 early cancel（不计 started）；
  已过期 deadline + flag 同时成立仍为 504 `search_deadline_exceeded`（deadline
  优先）；直接 core 检查证明 `SearchDeadlineExceeded` 不被事后 flag 重写，
  只有真实 checkpoint 的 cancel stop 映射为 `SearchCancelled`。
- `real_git_a_b_raw_blob_oracle_midscan_cancel_and_recovery`：公开真实临时
  Git A/B 两代提交 + dirty/untracked future，独立 raw blob
  (`git ls-tree`+`git show <commit>:<path>`) oracle 验证 A/B 正常有序
  hits/byte/UTF-16 坐标（含非 ASCII 前缀与 B-only 命中、A/B 差异、dirty/future
  不可见）；在 B 代非空候选上 gate 到已扫描第一个候选文件且已收集首个 match
  后的下一个 checkpoint（checkpoint #4，skip=3）drop handler future → 实际中途
  取消、started=1/finished=0/errored=0/cancelled=1，随后 file 与 search
  请求恢复并逐项匹配 raw blob oracle。
- `search_future_drop_while_queued_counts_only_queue_cancel_and_first_still_succeeds`：
  排队期 future drop → 仅 `queue_cancelled_total=1`、不启动第二个 blocking work；
  第一个 worker 释放后 200 正常完成。
- `parallel_searches_cancel_only_dropped_one_and_other_succeeds`：两请求并行只 drop
  其中一个 → 另一请求正常 oracle 成功，最终 success=1 / cancelled=1、gauges 归零。
- `search_deadline_and_wrong_pin_keep_existing_metrics_and_cancel_flag_is_idempotent`：
  正常 deadline 仍 504 `search_deadline_exceeded`（errored=1/cancelled=0）、wrong
  pin 仍 409（errored=1/cancelled=0）、取消标记幂等、取消-成功 race 中完成后
  guard drop 不追改 success 计数。
- `real_tcp_production_full_close_is_not_counted_cancelled_and_recovers`：真实 TCP
  完整发送 GET、worker 进入 checkpoint、client drop；生产路由 cancellation=0、
  worker 成功回收、后续真实 TCP file 请求 200。
- `real_tcp_half_close_production_route_is_not_counted_cancelled`：真实 TCP 半关闭
  (`SHUT_WR`)；生产路由 cancellation=0、worker 正常成功回收，不把半关闭当取消。
- `real_tcp_transport_diagnostic_drops_handler_future_on_full_close_and_half_close`：
  test-only 路由诊断真实 axum::serve/hyper 在完整 close 与半关闭两种 FIN 上都 drop
  handler future（因此生产不能绑定该信号）。
- `real_tcp_normal_search_positive_control_matches_local_oracle`：真实 TCP 正常完成
  正控，200 JSON 与本地 oracle 完全相等（5 个有序 hits、complete=true、
  truncated=false、counters 一致）。
- 覆盖矩阵对应：queued disconnect（`search_future_drop_while_queued...` +
  既有 `cancelled_while_queued...`）、running disconnect（确定性 future drop +
  test-route 真实 TCP 诊断）、正常完成（真实 TCP 正控 + `just race` 完成后 drop）、
  deadline（本单测 + `crates/xref-server/tests/search_deadline.rs`）、wrong pin、
  两请求并行只取消一条、取消-成功 race、重复 `cancel()`/guard drop 幂等；
  granted-but-not-started（`granted_but_not_started_cancel_uses_independent_metric_and_recovers`）
  通过 prestart gate 证明已取得 permit/lease 但执行未开始时取消走独立
  `search_cancelled_before_start_total` 且不计 started/finished/errored；runtime
  在任务真正开始前取消/连接获取失败沿用既有
  `admission_records_never_started_without_execution_duration_samples` 与
  `cancelled_while_queued_never_starts_blocking_work_and_cleans_gauges`。
- 既有 #173 lease 顺序 success/error/panic hook、legacy permit-before-store 负控、
  #56 deadline/queue timeout/其他 route 测试继续全部通过；`health-response.schema.json`
  同步新增 `search_cancelled_executions_total` 与
  `search_cancelled_before_start_total` 字段并保持 `executions_finished_total
  = succeeded + errored + panicked` 旧口径。

## 非声明

- 本票未实现真实 TCP 断连下的运行中取消（transport blocker/typed limitation 如上）；
  不声称已完成客户端断连 worker 回收的生产效果，不将确定性测试伪造为真实 TCP 证据。
- 不包含 AST search、context/refs/history、CLI/MCP adapter、队列策略或强制抢占；
  不声称全路径即时终止。
