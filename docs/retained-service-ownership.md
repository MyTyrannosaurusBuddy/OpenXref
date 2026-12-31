# 服务内固定代请求选择与单文件历史会话 ownership（#188 / #34）

`crates/xref-server/src/retained_service.rs` 建立 **service-internal opt-in**
的固定代请求选择与单文件历史会话 ownership 基础。它不是新的 HTTP 路由，
也不修改默认 `AppState`/`serve()`、任何公开 HTTP 响应格式、现有
`POST /api/v1/context`/`GET /api/v1/file/history/pages` 请求/token 协议、
MCP、transport、Web、CURRENT 发布、GC/删除或部署行为。该模块目前只由服务
内部 harness/库调用方显式构造使用；未来如何把请求按代接入具体 HTTP/
session store/token 路由是后续独立票的范围。

## 接口与固定根

- `RetainedService::new(index_dir, repo_root, RetainedServiceOptions)`：
  - `index_dir` 固定一个已存在的 index root，交给 #185
    `RetainedPoolRegistry`（`RetainedPoolRegistryOptions` 原样复用）；模块
    自身从不读写 `CURRENT`，也不会按请求接受另一个 root/路径来定位别的
    index。
  - `repo_root` 固定一个已授权本地 repository root；单文件历史会话只使用
    该固定根与选定 generation 的 manifest `source_revision`，不从请求参数
    选择别的仓库/HEAD/工作树。
  - `workers` 是请求准入并发上限，构造时钳制到 `1..=MAX_WORKERS` 且不超过
    registry 硬总 SQLite 连接上限（`max_resident_generations ×
    workers_per_generation`）；`max_queued_requests` 是等待准入的显式有限
    队列上限；`queue_timeout` 是等待超时。零并发/零队列/零超时/空 repo root
    在构造时返回 typed `InvalidOptions`。**并发上限口径**：`workers` 按全部
    `max_resident_generations` 驻留时的最坏总连接数预留，不是“当前驻留代的
    可用连接数”；每个 generation 的实际连接数仍只是
    `workers_per_generation`。因此当前只驻留一个 generation 而 `workers >
    workers_per_generation` 时，同一代的超出租约请求会得到 typed
    `NoIdleConnection`（不抢占、不 per-request 扩池、不突破各有界上限）；
    跨代并发请求则各自使用对应 generation 的 pool，合计仍受
    `workers`/总连接硬上限约束。
  - `history: FileHistoryPagesOptions` 原样复用 #84/#183 的容量、TTL、页大小
    与扫描/输出预算规则（包括 `effective()` 的 `.max(1)`/clamp 及测试时钟），
    不新造 TTL 或分页预算。
- 操作员/本地显式控制（均委托 #185 registry）：
  - `initialize_default(generation)`：一次性初始化内存默认代，返回固定该代的
    `PreparedRequest` ownership。
  - `switch_default(expected, target)`：显式 CAS；目标已驻留时复用同一
    `Arc<SearcherPool>`，不重新加载/不 churn lease；冷加载失败或 expected
    不匹配保持旧默认、resident/gauges/容量不变。
  - `pin_generation(generation)`：唯一允许显式 cold-load 的 pinned 路径，仍受
    registry `max_resident_generations`/hard connections 与
    `LoadInProgress`/`CapacityExceeded`/`LoadFailed` 有界约束。
  - `release_resident(generation)`：沿用 #185 fail-closed 语义；默认代不可
    释放，任何外部 `Arc`/请求/response/session/checkout holder 存在时返回
    `PoolStillReferenced`；成功时在 registry 锁内完成真实 SQLite/lease drop
    后才归还容量。
- **service owner 身份**：每个 `RetainedService::new` 分配进程内单调、不复用
  的私有 `service_owner` id。`PreparedRequest` clone 沿用同一 owner；
  `execute_prepared`/`execute_prepared_raw` 在 `acquire_admission` 之前校验
  owner，不匹配返回 typed `ForeignPreparedRequest`，零 admission 计数、零排队、
  零 closure、零 checkout（即使两个实例使用相同 index/repo root 也不可互用
  账本）。`RetainedHistorySessionId` 字段私有，包含 owner + 本地 serial；
  `continue_history_session`/`cancel_history_session` 只接受本实例真实返回的
  handle，外部实例 handle 返回 typed `ForeignHistorySession` 且不触碰本实例
  同号会话。
- `RequestGenerationSelector::{Default, Pinned(String)}` +
  `prepare_request(selector)`：
  - `Default` 在 registry 锁内原子取得默认代 `Arc<SearcherPool>`；`Pinned`
    只在 **已驻留** 代中原子 clone 同一 `Arc`。未知格式/不存在/已释放/非驻留
    pin 返回 typed `InvalidGeneration` 或 `PinNotResident`，绝不自动 cold-load、
    不读 CURRENT、不回落默认代。
  - 返回 `PreparedRequest` 是固定代 ownership guard；其 `acquire_checkout()`
    返回真实 `PooledSearcher` checkout（`PoolCheckoutLease`）并保持该代 Arc。
- 请求执行：`execute_prepared`/`execute_request`、现有服务侧查询函数
  `file_window_json`（调用既有 `file_window_json`）和 `point_xref_json`
  （调用既有 `point_xref_json`），输出与对应服务端查询函数同形 JSON；
  `RetainedResponse` 持有 `PreparedRequest` 直至 response drop，确保排队、
  checkout/执行、序列化以及调用方消化 response 期间不会按默认代重新选择。
- 真实单文件历史会话：
  - `open_history_session(selector, path, page_size)`：选择固定代，复用
    `open_file_history_session_for_snapshot` + `FileHistorySession::next_page`
    真实 #83/#84 读逻辑返回第一页；`has_next=true` 时把 session 存入有界
    service session 表并返回内部 `RetainedHistorySessionId`；无下一页时直接
    返回 terminal page（不占 session slot）。返回 `RetainedHistoryPage` 是
    既有 `FileHistoryPage` + 可选内部 session id，不是 HTTP `fhp1` token。
    **两阶段发布与取消安全**：`pending_initial` reservation 只由 caller 的
    async future 持有；blocking worker 只做真实 Git 页读取并返回未发布
    session parts（history/commit/path/pool Arc 等，不含 reservation、不插入
    表）。`join.await` 返回后到分配 id/发布/返回之间零 `.await`，由仍存活的
    caller 同步发布；若 caller 在排队/worker 执行/join 期间被取消，caller
    reservation drop 归还 pending，未发布 parts/response drop 回收 pool Arc，
    不会产生无人收到 id 的 active session（不依赖 TTL 清理）。成功初始页
    仍正常发布并续完真实 Git 序列。
  - `continue_history_session(session_id)`：只使用 session 捕获的固定代
    `Arc<SearcherPool>`/snapshot/recorded commit/path；不接受 generation
    selector、不重新解析默认代、不读 CURRENT。每次续页重新校验 checkout
    snapshot 与 session 捕获的 commit/path；终态/错误/过期时清除 session。
    **交付 guard 与 lock-free pending owner**：每个 session 有单一 lock-free
    `delivery_pending: AtomicU64` token（0=none）；caller 在 admission 之前用
    CAS `0 -> my_token` 预留，完全不触碰 `std::sync::Mutex` session state，
    因此即使 blocking worker 在真实 Git `next_page` 期间持 state lock，另一个
    `continue_history_session` 或 `cancel_history_session` 也立即返回 typed
    `HistorySessionBusy`（不阻塞 Tokio runtime 线程/不排队/不持 checkout 等待/
    不消费下一页/不覆盖 token）；expiry purge 见非零 pending 跳过 session（不把
    已消费未交付页强行丢给清理）。worker 在 blocking 线程拿 state lock 后再次
    校验 token，消费真实下一页后附带 armed guard；caller 成功交付时同步
    `commit()` 仅用 CAS `my_token -> 0`（不拿 state lock）；若在交付前被取消/
    丢弃则 guard 在仍持有非零 token 时用 lock-free `terminal: AtomicBool` 置
    terminal、对 state `try_lock` 机会式清 history（拿不到也不阻塞 runtime，
    session 最后 Arc drop 自然释放真实 `FileHistorySession`）、立即从表移除，
    最后 CAS 释放自身 token（旧 id 立刻 typed `HistorySessionUnavailable`，
    绝不静默漏掉已消费页）；admission 前取消且尚未消费页的 guard drop 只 CAS
    释放自身 token，不误删未消费 session；token 比较防 ABA。已经交付到外部
    `RetainedResponse`/`RetainedHistorySession` holder 的 pool/required lease
    继续保留到其自身 drop，符合 fail-closed 语义。
  - `cancel_history_session(session_id)`：显式取消并移除 session ownership；
    使用与 continuation 相同的 lock-free atomic token CAS 取得独占 reservation
    （并发 continue/cancel 立即 typed `HistorySessionBusy`，无 check-then-lock
    TOCTOU 窗口）；取得后用 `try_lock`，WouldBlock 返回 typed Busy、Poisoned
    返回 `HistorySessionPoisoned`，绝不在 async caller 阻塞等 state mutex；
    取得后先判 terminal（已终止返回 false），实际移除/终止的 owner 返回 true
    并以 RAII token guard 在所有路径释放 token；并发两次 cancel 最多一个
    `Ok(true)`，后续 cancel 返回 false。`history_stats()`/`RetainedServiceStatus`
    暴露活动 session、pending initial（含初始页在队列中已预留的容量）、容量/
    TTL/预算上限。

## 锁序、排队与读租约计量

- **不持 registry 锁跨请求/会话**：registry 锁只覆盖
  initialize/pin/switch/default_pool/get_resident/release 的短临界区；请求
  选择完成后立即释放。队列等待、`spawn_blocking` 执行、JSON 序列化、response
  持有和 Git 历史分页均在 registry 锁外。
- **请求准入**：复用现有 `AdmissionMetrics`、`WaitGuard`、`PermitGuard`、
  `AdmittedLease` 与 `ExecutionGuard` 的计数/RAII 语义（`admission_stats()`
  与现有 `AdmissionStats` 字段/单位一致）。全局最多 `workers` 个已准入请求；
  等待者由 `max_queued_requests` 显式限制，超限立即 typed `QueueSaturated`
  并计 `status().queue_saturated_rejections_total`，等待超过 `queue_timeout`
  返回 typed `QueueTimeout`（现有 queue timeout 计数同步递增），不会无限
  排队。每个执行只做一次 `SearcherPool::acquire()`；`AdmittedLease` 保证先归还
  SQLite connection 再释放 admission permit，正常/错误/panic unwind 都清理。
  单个 worker checkout 被外部/测试持有时，另一请求得到 typed
  `NoIdleConnection`，不抢占、不新建 pool、不绕过连接上限；请求 closure
  panic 被捕获为 typed `ExecutionPanicked`，permit/checkout/ownership 仍
  全部释放。默认 `serve()`/`AppState` 队列与输出格式完全未改。
- **会话容量/TTL**：沿用现有 `FileHistoryPagesOptions.effective()` 的真实
  `.max(1)`/clamp、`max_active_sessions`、`idle_timeout_ms`、
  `max_lifetime_ms`、`page_size_*`、`max_commits_scanned`、
  `max_output_bytes`。初始会话在进入请求队列前用 RAII 预留
  `sessions.len() + pending_initial < max_active_sessions` 容量；队列拒绝/
  超时/取消/错误/panic 时 Drop 归还 pending；初始页 terminal 不插入 session；
  插入时 pending 转 active。过期判定与现有 adapter 相同：
  `now-created >= max_lifetime` 或 `now-last_used >= idle_timeout`；lookup/
  reserve/status 的清理只对可 `try_lock` 的 session 生效，不阻塞在途 Git
  操作，在途 continuation 取得 session 锁后会再次检查过期。续页成功后刷新
  `last_used_ms`（不把 Git 处理时长计为客户端 idle），terminal/error 清除历史。
- **读租约与 checkout**：每个 session 持有 `Arc<SearcherPool>`（因此持有其
  required #57 `ReaderLease` 与 generation 身份）以及真实
  `FileHistorySession`，但**不**在页间永久持有 `PooledSearcher`/SQLite
  checkout；只有打开/续页的阻塞执行期间通过正常请求准入取得 checkout 并在
  返回前归还。默认代、显式 pin、活动 session、未 drop 的 response/checkout
  都会使 `release_resident` fail-closed；`diagnostic_plan`/`gc-plan` 可见
  `active_reader_information.readers[].generation` 与
  `protected_generations[].reasons` 中的 `active_reader_lease`。显式取消、
  终态/错误 drop、TTL 过期清理或最后 holder 释放后，session/response Arc 均
  被 drop，registry 才能完成真实连接/lease 归还并允许 C 显式加载。
- **会话所有权不变量**：session 创建前固定 generation/snapshot/recorded
  commit/path；continuation 只能取得该 session 捕获的代，不能借 session
  handle 或继续页切到当前默认/未来代；opaque session id 不编码 token，也不
  承诺 HTTP token 跨代迁移。真实 `FileHistorySession` 的顺序、累计扫描/输出
  预算、错误永久失败态和 partial 规则原样保留。

## 真实测试覆盖与边界

集成测试 `crates/xref-server/tests/retained_service_ownership.rs`（6 项）使用
真实临时 Git A/B/C（4 个 prelude 修改 + A/B/C 三个 generation；B manifest
内容 pack 明确引用 A generation；C 构建后 dirty 工作树/untracked 内容存在）、
真实只读 SQLite pools/required leases、真实既有 file/xref 查询函数和真实
`FileHistorySession`：

- A/B/C 同路径 `src/history.c` 上同名符号 `shared_name` 的原始 Git blob 内容、
  UTF-16/byte/line 定义坐标与 file window 行序列独立 oracle；
- 请求在选代/checkout 后 barrier 暂停时执行真实 CAS A→B：暂停请求返回 A 的
  原始 coords；默认/显式 B 请求返回 B；B→A 回滚复用原 A `Arc`、无重新加载/
  lease churn；B→A→B 后 C 容量拒绝、无 C lease；未知/释放后 pin typed
  `PinNotResident`，load attempt 不增加；
- 并发 A/B 请求在 barrier 同时持有各自固定代 checkout；单 worker checkout
  被持有时另一请求 typed `NoIdleConnection`、permit/checkout 全部回收；
  bounded queue 满 typed `QueueSaturated`、等待超时 typed `QueueTimeout`；
  closure panic 返回 typed `ExecutionPanicked` 后 permit/checkout/ownership
  归零；
- 活动 session 不占页间 checkout（可正常 acquire/释放）；请求 response、
  checkout、session 任一方持有 A 时 `release_resident(A)` 均
  `PoolStillReferenced`，`gc-plan` 含 A/B `active_reader_lease`；显式 cancel
  后 session 不可 continue、A 真实连接/lease 释放、C 才可显式 pin/load；
- A history session 在请求队列中预留 pending initial 容量（容量满时第二个
  open typed `HistoryCapacityReached`）、其初始打开在真实 CAS A→B 期间排队后
  仍取得 A 的第一页并跨默认切换完成 A 全序列；A/B/C session 的完整 commit
  序列与 raw Git `git log --format=%H <commit> -- src/history.c` oracle 逐项
  相等；活跃容量上限/幂等显式 cancel、复用 TTL 的 idle 过期与绝对
  max-lifetime 过期清理均有真实时钟控制；
- 服务全部请求/会话/诊断操作前后对 `CURRENT`、manifest、content packs、
  segments、SQLite 主 DB（排除正常 `.reader-leases` 与 `-wal`/`-shm`
  sidecar）做字节指纹比较，保持不变；
- 双服务负例（`foreign_service_prepared_request_and_history_session_handles_fail_closed`）：
  两个独立真实 Git/index 根（以及同根第二实例）的 `PreparedRequest` 交给另一
  实例 `execute_prepared` 返回 typed `ForeignPreparedRequest`，closure 调用数
  为 0、目标实例 admission 统计完全不变、A/B 默认与 Git blob oracle 不受影响；
  A/B 真实首个 history session 的本地 serial 均为 1 但 owner 不同，把 B 的真实
  id 交给 A `continue`/`cancel` 均返回 typed `ForeignHistorySession`，不触碰 A
  同号 session，两实例各自继续页仍读取各自 raw commit 序列；
- 取消控制（`cancelled_history_open_and_continuation_fail_closed_without_leaks`）：
  使用现有 injectable clock 在真实第一页完成后阻塞 blocking worker，abort
  async caller（JoinError cancelled）后放行：`pending_initial=0`、
  `active_sessions=0`，A 非同默认代 release 成功/C 可加载；未取消初始页仍能
  正常续完原 Git 序列。续页在真实下一页消费后阻塞，abort 后放行：旧 id 立即
  unavailable、active/pending 归零，guard 移除 session 后独立外部 holder 仍
  拒绝 release 并保持 `active_reader_lease`，drop holder 后 A lease 真实归还；
  重新 open 可完整取得原 A commit 序列；#211 明确有界 cleanup fence：
  admission idle 不代表已被取消 blocking task 的 result/delivery guard 已析构，
  测试以 `wait_history_cleanup`（有界检查 admission idle + active_sessions=0 +
  pending_initial=0）与 `release_resident_when_unreferenced`（有界等待 pool
  holder 释放）替代瞬时断言，并加入负控（未放行 gate、保留 active session、
  保留 external holder 时均不得误判完成且有界退出）；所有取消/丢弃异步结果后
  尚可能持有 worker/guard Arc 的 A release（含初始 open abort 与 parked
  continuation drop）均走有界 pool-release fence，不把 admission/history
  gauges idle 当作 pool 已释放；释放 A 后 C 可入住/释放，fresh A raw Git
  oracle 全序列无丢页。GateClock 改为有界 `recv_timeout` +
  诊断记录，另有 `retained_service_gate_clock_is_bounded_and_cleans_up_on_failures`
  覆盖 timeout/disconnected/dropped-entered 异常路径；生产语义未改；
- 并发续页/未 poll 交付控制（`concurrent_continuation_while_delivery_pending_is_busy_and_fails_closed`）：
  真实 Git page_size=1，使用 injectable clock 在第一次 continuation 的 worker
  消费第 2 条提交后阻塞（worker 仍持 state lock）；此时第二 continue 必须在
  <100ms 内立即 typed `HistorySessionBusy` 且 admission 统计不变（验证 lock-free
  预留不阻塞 Tokio runtime），cancel 同样立即 Busy；解除 gate 等真实 worker
  执行结束/permit 归还但**不再 poll 第一次 caller future**（页面已消费、guard
  未 commit 仍持 token）；此确定性 barrier 同时证明 admission 已 idle 但
  JoinHandle output/delivery guard 尚持有（有界 cleanup 负控拒绝误判完成，
  随后仍可正常 poll 交付）；B 默认代请求正常、A 仍因 pending session 拒绝
  release；恢复 poll 第一次
  future 成功 commit 并得第 2 条提交，下一 continue 顺序得第 3 条。随后再次
  将 continuation park 在消费第 4 条后，drop 未 poll 的 caller future：guard
  fail-closed 移除 session，有界 cleanup fence 等到 active/pending 归零，第二
  continue 立即 `HistorySessionUnavailable`，cancel 返回 false，A release 成功/
  lease 归还；
  最后真实双 cancel 控制：第一 cancel 在持有 state lock 刷新 last_used_ms 时被
  injectable clock 暂停，第二 cancel 在 <100ms 内返回 typed
  `HistorySessionBusy`（不阻塞 runtime），放行后第一 cancel `Ok(true)`、
  active=0，随后 cancel `Ok(false)`。

#191 已在 `docs/retained-service-http.md` 增加一个显式 opt-in 的 service-internal
HTTP Router harness，仅把既有 `GET /api/v1/file` 与 `GET /api/v1/xref` 薄接入
本服务；默认 `serve()`/`AppState` 仍未接入，其余路由/history token/管理
HTTP/部署仍未验证；本模块自身接口/语义不变。

#238 另新增服务内有序双固定代 request/response ownership 基础（不接 HTTP、
不改本文件的单代行为），见 `docs/retained-service-pair-ownership.md`。

**明确未验证/未宣称**：公开 HTTP 热切换、为现有 HTTP 路由按请求选代、
`GET /api/v1/file/history/pages` 现有 `fhp1` page token/session store 的跨代
迁移、管理 HTTP/新路由、自动 watcher/GC/安全删除、目录/多文件历史、file diff
pair、跨项目或完整 context 多代迁移、远程部署。任何改变公开接口/路由/token
协议的事项另开票；本票仅提供最小可复用的服务内部接口与所有权基础。
