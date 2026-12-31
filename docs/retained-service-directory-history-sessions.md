# 服务内固定代目录历史分页 session ownership 基础（#242 / #34）

本票只在 `crates/xref-server/src/retained_service.rs` 既有
`RetainedService` / `PreparedRequest` / `RetainedPoolRegistry` / bounded
admission 与 #95 `DirectoryHistorySession` 之上增加 **service-internal
fixed-generation 目录历史分页 session ownership 基础**，供后续独立票适配既有
`GET /api/v1/directory/history/pages`；**不是** HTTP 路由或 token 协议：

- 不新增/修改任何 HTTP 路由、`dhp1` token、默认 `serve()`、`AppState`、
  CLI、MCP、Web、OpenAPI/schema、SQLite/索引格式、管理/GC/deletion、
  watcher 或部署；前 24/25 条 retained HTTP 路由与现有
  `/api/v1/directory/history/pages` 行为均不变。
- 不复制 Git first-parent/tree OID/预算/分页算法：直接调用真实
  `open_directory_history_session_for_snapshot` 与
  `DirectoryHistorySession::next_page`，目录 path 规范、partial/terminal/
  error 语义原样保留。
- 不提供任意请求 selector/path/commit/revision/page_size/budget override；
  每个 session 在 open 时固定为运维显式 pinned resident 或一次性 default
  capture 的 generation/pool，并在整个 session 生命周期内绑定
  recorded commit、literal directory path、fixed page_size、
  scan/output budget；continuation 只接收 typed service handle，不能重新
  resolve default/CURRENT/HEAD/worktree，也不能跨服务或跨文件/目录句柄误认。
- 保留既有单文件 `FileHistorySession` 全部 #194/#211/#221 delivery/cleanup
  保证与 `FileHistoryPagesOptions` 上限；目录缓存使用独立容量/TTL/统计与
  `DirectoryHistoryPagesOptions` effective 规则，不无限增长、不改变文件配额。

## 配置与公开 API

既有 `RetainedServiceOptions` struct literal 保持未改（不新增字段），避免
破坏所有既有构造/测试。新增独立显式构造器：

```rust
let service = RetainedService::new_with_directory_history_options(
    index_dir,
    repo_root,
    options,                   // existing RetainedServiceOptions (file history unchanged)
    DirectoryHistoryPagesOptions {
        max_active_sessions,
        idle_timeout_ms,
        max_lifetime_ms,
        page_size_default,
        page_size_max,
        max_commits_scanned,
        max_output_bytes,
        now_ms: Some(injected_clock), // None -> per-store monotonic origin
    },
)?;
```

- `RetainedService::new(...)` 等价于传入
  `DirectoryHistoryPagesOptions::default()`，既有行为/调用方不变。
- `DirectoryHistoryPagesOptions::effective()` 复用既有 clamp 规则：
  `max_active_sessions>=1`、`idle_timeout_ms/max_lifetime_ms>=1`、
  `page_size_max.clamp(1, MAX_DIRECTORY_HISTORY_PAGE_SIZE)`、
  `page_size_default.clamp(1, page_size_max)`、
  `max_commits_scanned.clamp(1, DEFAULT_MAX_COMMITS_SCANNED)`、
  `max_output_bytes.clamp(1, DEFAULT_MAX_OUTPUT_BYTES)`；支持 server
  injected clock（`Arc<dyn Fn() -> u64 + Send + Sync>`）。
- 新增独立 service-only typed 类型：
  - `RetainedDirectoryHistorySessionId { service_owner, serial }`（`get()`），
    与 `RetainedHistorySessionId` 为不同类型，编译期不可混用；不同
    `RetainedService` 实例有进程唯一 owner，即使 local serial 相同也 typed
    `ForeignDirectoryHistorySession`。
  - `RetainedDirectoryHistoryPage { session_id: Option<...>, page: DirectoryHistoryPage }`：
    `session_id` 仅在 non-terminal 时 `Some`，不是 HTTP token。
  - `RetainedDirectoryHistorySessionStats { active_sessions, pending_initial,
    max_active_sessions, idle_timeout_ms, max_lifetime_ms, page_size_default,
    page_size_max, max_commits_scanned, max_output_bytes }`，由
    `RetainedService::directory_history_stats()` 返回并先清理过期 session；
    与 `history_stats()` 文件统计完全独立。
  - `RetainedDirectoryHistoryIdentityMismatch { session_id, expected_commit,
    expected_path, actual_commit, actual_path }`。
- 新方法：
  - `open_directory_history_session(selector, path, page_size) ->
    Result<RetainedResponse<RetainedDirectoryHistoryPage>, RetainedServiceError>`：
    校验 `1..=page_size_max`（typed `InvalidDirectoryHistoryPageSize`，在
    prepare/reservation/admission 前），捕获 resident `PreparedRequest` 后在独立
    目录配额中做 caller-side bounded reservation（`pending_initial`，Drop
    RAII），再走既有 `execute_prepared_raw` admission/checkout/worker RAII。
    worker 内校验 serving snapshot id，构建 `source_revision_manifest`，以
    `DirectoryHistorySessionOptions { max_commits_scanned, max_output_bytes }`
    调用真实 #95 open + 第一页 `next_page(page_size)`；校验 page 的
    recorded commit/path 与 session 身份。仅当 `page.has_next` 时发布 active
    session（持有 `Arc<SearcherPool>` 及其 required #57 reader lease，不持
    SQLite checkout）；terminal 页不建 active session。join 结果之后无
    `.await`，取消 open（queued/running/worker-return-before-publish）会
    drop unpublished parts 与 reservation，不发布无主 session。
  - `continue_directory_history_session(session_id) ->
    Result<RetainedResponse<RetainedDirectoryHistoryPage>, RetainedServiceError>`：
    查找 typed handle（foreign -> `ForeignDirectoryHistorySession`；不存在/
    terminal/cancelled/expired -> `DirectoryHistorySessionUnavailable`）；
    通过 lock-free atomic CAS 预留唯一 delivery token（并发 continuation/
    cancel -> `DirectoryHistorySessionBusy`，不消费页、不入队、不阻塞 async
    caller 于 worker 持有的 state mutex/Git mutex）；以 session 捕获的 pool/
    generation/snapshot/recorded commit/path/fixed page_size 构造
    `PreparedRequest` 走同一 admission/checkout/worker；worker 在 state lock
    下重新检查 terminal/owner/expiry/identity 后调用真实
    `DirectoryHistorySession::next_page(page_size)`。只有成功取得页才
    `mark_page_consumed`；页 has_next 时返回 `session_id=Some` 并在 join
    结果后同步 commit delivery token；terminal 页清除真实 session、标记
    terminal 并从表移除，返回 `session_id=None`。worker/闭包错误、identity
    mismatch、expiry 均清空/终止并移除 session，typed error 保留。
  - `cancel_directory_history_session(session_id) -> Result<bool, RetainedServiceError>`：
    与 continuation 共用 lock-free pending token 与 state `try_lock`（不阻塞
    runtime 线程）；并发 continuation/cancel 得 typed Busy；成功清空真实
    session、标记 terminal、移除表项并返回 true；已 terminal/unknown 返回
    false。注入 clock 的读取在 `try_lock` 之前：clock panic 只会释放本次
    reservation（token guard），未修改且未中毒的 session 可安全重试；若
    `try_lock` 命中已 poisoned 的 state，则在不阻塞的前提下 `into_inner`
    清空真实 history、标记 terminal、精确移除该表项，再返回 typed
    `DirectoryHistorySessionPoisoned`。
- 新 typed errors（`RetainedServiceError` 新增，既有单文件 variants 不变）：
  `DirectoryHistory(Box<DirectoryHistoryError>)`（透明保留
  `HistoryError`/`DirectoryUnavailable` 等既有目录错误）、
  `ForeignDirectoryHistorySession`、`DirectoryHistoryCapacityReached`、
  `InvalidDirectoryHistoryPageSize`、`DirectoryHistorySessionUnavailable`、
  `DirectoryHistorySessionBusy`、`DirectoryHistorySessionExpired`、
  `DirectoryHistorySessionPoisoned`、`DirectoryHistoryIdentityMismatch`。
  为控制错误枚举大小/`result_large_err`，`DirectoryHistoryError` 与 identity
  mismatch 细节使用 `Box` 存储，Display/typed structure 保留。

## ownership / 取消 / 清理顺序

- ** Reservation & 两类配额**：目录 store 独立维护
  `sessions.len() + pending_initial <= max_active_sessions`，与文件
  `RetainedHistorySessionStore` 配额/TTL 完全分开；pending 在 admission 前
  预留，成功发布 active session 时转入 `sessions` 并清除 pending；失败/
  取消时 caller-side Drop 递减 pending。
- **一页一 checkout**：open/continue 仅在 worker 执行期间通过既有
  `execute_prepared_raw` 取得一个 SQLite checkout 与 admission permit；
  session/response 不持 checkout 跨页，页间仍可正常 `acquire_checkout`
  探测/其它请求。
- **Session pool ownership**：non-terminal active session 持一份
  `Arc<SearcherPool>`（及 #57 required lease）直到 terminal/cancel/error/
  expiry/service drop；每代仍一份 backing pool/lease（B/B 共享同一代合法），
  不 cold-load、不读 CURRENT。返回的 `RetainedResponse` 也持同代
  `PreparedRequest`：terminal 页虽无 active session，response 存活期间非默认
  代 `release_resident` 仍 `PoolStillReferenced`，drop response 后才释放。
- **Open 取消**：queued 取消清 pending；worker 已消耗第一页但未发布时取消，
  调用方 future drop 掉 unpublished parts（真实 `DirectoryHistorySession`）
  与 reservation，不插入 active session；worker 仍在阻塞期时其捕获 pool Arc/
  permit 保持到实际退出，之后池/lease 可回收。gate/清理顺序均沿用
  `execute_prepared_raw` 的 RAII（checkout -> pool ownership -> admission
  permit）。
- **Continuation 取消 / panic / poisoned 清理**：
  - queued（尚未进入 worker）普通取消：delivery guard
    `page_consumed=false`、未处于 unwind 且 state 未 poisoned 时仅释放
    pending token，真实 session/下一页未变，可安全重试且不跳页；
  - 已消耗页但尚未交付（running worker / worker-return-before-handoff /
    future drop）取消，或 worker/闭包 panic unwind（含 injectable clock
    panic 被 `catch_unwind` 转成 typed `ExecutionPanicked` 的路径）或 state
    mutex 已 poisoned：`DirectoryHistoryContinuationDelivery::drop` 在仍持
    exclusive token 时 fail closed：标记 terminal、非阻塞清空真实 session
    （poisoned 时 `into_inner` 恢复 guard，不阻塞 runtime）、精确移除表
    项、释放 token；之后 continuation typed Unavailable、cancel false；
    panic 不等待 TTL，也不留下 capacity/pool/lease 泄漏；不跳页；
  - worker 内的真实 `next_page` Git/对象错误、identity mismatch、expiry：
    session terminal/remove、delivery token 释放、typed error 返回；
  - 并发同 session continuation/cancel：CAS token 失败立即 typed Busy，零
    admission/page 消耗，不阻塞 async caller；
  - 所有 injectable clock 读取均在 session state mutex 之外（continuation
    pre-page 在加锁前读取；post-page 刷新 idle 时先释放 guard、仍持
    exclusive token 读取 clock 后再加锁写回；cancel 在 `try_lock` 前读取），
    避免 clock panic 毒化 state mutex。
- **TTL/expiry**：idle/max lifetime 使用 `DirectoryHistoryPagesOptions` 注入
  clock；lookup/stats 会清理过期 session；成功页刷新 idle last_used（仅
  has_next 且完成页后），但 created_ms + max_lifetime 不因活跃而延长；
  pending delivery token 的 session 不会被 expiry purge 移除，交给 delivery
  guard/worker 负责 fail-closed/正常释放；若 purge 遇到无 pending token 的
  poisoned state，则以非阻塞 `into_inner` 清空真实 history、标记 terminal
  并移除该表项，不留下不可恢复的 owner。
- **Service drop**：`Arc<RetainedService>` 最后一个引用 drop 时目录 store
  与所有 active sessions/真实 DirectoryHistorySession/捕获 pool Arc 一并
  drop，reader leases 释放（若存在外部 response/PreparedRequest holder 则由
  其 drop 决定）。

## 测试覆盖

新增 `crates/xref-server/tests/retained_service_directory_history.rs`（7 项，
全部真实本地临时 Git/索引，不使用外部数据、不做漏洞探测）：

1. `retained_directory_history_real_git_oracle_merge_literals_root_sequences_and_ownership`：
   真实 A/B/C 首父链含 merge、side-only 分支、merge 后根目录/目标目录修改、
   删除重建、无关提交、`src/中文 空格+%2B目录` 与相邻前缀 sibling、根级
   `topdir`、C 后 live HEAD D + dirty/untracked；pinned A page_size=1 全页与
   #95 实际 page sequence/fields/budgets 逐页相等，entries commit 序列与独立
   raw Git `rev-list --first-parent`/tree OID diff oracle 相等；A session 期间
   default B->A->C 切换、B 独立文件读、A 非默认 `PoolStillReferenced`、cap2
   满时 C `CapacityExceeded`、terminal 后 A 可回收/C 可重新 default 切换回收；
   root-level TOP page_size=2 oracle 对拍；index/Git/CURRENT 只读指纹不变。
2. `retained_directory_history_budgets_caps_shallow_page_errors_and_readonly`：
   DirectoryHistoryPagesOptions effective 值/stats、invalid page_size
   0/max+1 前置 typed error 无副作用；scan cap 2 / output cap 1 真实 partial
   与 #95 逐页相等、独立 Git oracle 前缀、incomplete reasons/terminal flags；
   path 空/绝对/双斜杠/./../反斜杠/control/4097 与文件/缺失目录 typed
   InvalidPath/DirectoryUnavailable；非 Git root、dirty snapshot、plain
   directory snapshot typed provenance errors；真实 shallow repo
   `shallow_repository` partial 与 scan+shallow 组合 reasons 顺序；
   index/Git 只读指纹不变。
3. `retained_directory_history_capacity_ttl_foreign_quota_and_service_drop`：
   `new_with_directory_history_options` 注入 clock/容量 1/TTL；缺失 pinned
   generation `PinNotResident` 不 cold-load；目录/文件独立配额（目录满时真实
   `open_history_session`/`continue_history_session` 单文件序列仍正常，文件
   默认配额 32 未变）；跨服务同 serial handle
   `ForeignDirectoryHistorySession` 且两边 session 不受影响；显式 cancel
   幂等/Unavailable/lease 回收与 C 重新加载；queued pending reservation 占用
   容量并 typed `DirectoryHistoryCapacityReached`、取消清 pending；idle TTL
   与 max lifetime 注入 clock 过期；service drop 释放 session/pool/lease。
4. `retained_directory_history_queue_timeout_no_idle_and_queued_cancellation`：
   新 checkout 无空闲 `NoIdleConnection` 不泄漏 session/pending；单 worker
   queue saturation `QueueSaturated` / timeout `QueueTimeout` 且 reservation
   清理；queued open caller cancel 不创建 worker/session；活跃 session 页间
   可 acquire checkout（不跨页持连接）；queued continuation cancel 只释放
   delivery 保留 session，并发 continuation 在 queued 期间 typed Busy，之后
   安全重试第 2 页并完成全序列精确 oracle。
5. `retained_directory_history_running_cancellation_busy_and_fail_closed_gates`：
   GateClock 注入 clock 的确定性 barrier：open 在真实第一页完成后 worker
   返回前取消 -> unpublished session 不发布、pending 清零、阻塞 worker 仍持
   pool owner（负控 release `PoolStillReferenced`），释放 gate 后可回收；
   continuation 在页已消耗但未交付的 post-page gate 暂停时，并发 continue/
   cancel 立即 typed Busy（不阻塞 state lock、不改 admission），B 单代读仍
   工作；取消后 fail closed 移除 session、后续 Unavailable/cancel false、
   lease 释放；显式 cancel 持 state lock 时第二 cancel/continue Busy，gate
   释放后首个 cancel 成功结束。
6. `retained_directory_history_parallel_ab_sessions_and_interleaved_pages`：
   并行打开 A/B 两个 session（cap2）并交错续页，两代各自 #95 逐页/独立 Git
   oracle 对拍且序列不同；terminal response 无 active session 但 response
   存活期间 A `PoolStillReferenced`，drop response 后可 release；全部只读
   指纹不变。
7. `retained_directory_history_clock_panic_fail_closed_cleanup_and_cancel_retry`：
   真实 A/B/C Git、目录配额 1、resident cap2、B default、A pinned，注入
   一次性 panic `FaultClock`：pre-page（lookup 后 worker 第 2 次 clock）panic
   经 worker `catch_unwind` 返回 typed `ExecutionPanicked` 后立即
   active/pending=0、A 可 release/lease=0、B 新目录 session 与 C load 成功，
   推进 clock 到 10000ms 也不出现隐藏 poisoned session；post-page（已消耗页
   后第 3 次 clock）panic 同样 fail-closed 清空并释放 A；cancel 第 2 次
   clock panic 仅释放 token、未 poison、可重试 cancel 成功。queued cancel
   只释放 reservation 可重试由第 4 项回归；旧单文件/busy/no-idle/正常
   terminal 由既有套件回归。

未声称 HTTP body/token 生命周期、`dhp1` 协议、默认 serve/CLI/MCP/Web/
OpenAPI/schema/GC/deletion/hot-switch 或 #34 整体完成；仅本票 service-layer
基础，由独立票再接入既有 directory history pages HTTP 路由。

复现：

```bash
cargo test --locked -p xref-server --test retained_service_directory_history -- --test-threads=1
cargo test --locked -p xref-server --test retained_service_ownership -- --test-threads=1
cargo test --locked -p xref-server --test retained_service_pair_ownership -- --test-threads=1
cargo test --locked -p xref-server --test directory_history -- --test-threads=1
cargo test --locked -p xref-server --test directory_history_pages -- --test-threads=1
cargo test --locked -p xref-server --test retained_http_file_history_pages -- --test-threads=1
cargo test --locked -p xref-server --test retained_http_directory_history -- --test-threads=1
cargo test --locked -p xref-server --test api_v1 -- --test-threads=1
```
