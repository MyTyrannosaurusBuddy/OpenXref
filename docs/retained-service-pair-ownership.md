# 服务内双固定代请求/响应 ownership 基础（#238 / #34，单文件 diff 前置）

本票只在 `crates/xref-server/src/retained_service.rs` 既有
`RetainedService` / `PreparedRequest` / `RetainedPoolRegistry` / bounded
admission 之上增加 **service-internal 有序双固定代 request/response
ownership 基础**。它是后续 retained 单文件 diff pair HTTP adapter 的前置小块
库内基础，**不是** pair HTTP：

- 不新增/修改任何 HTTP 路由（前 24 条显式 opt-in 路由与默认路由均不变），
  不设置 pair 固定配置、严格参数、错误 precedence、owned body streaming 或
  HEAD/RST 语义（后续独立票验收）。
- 不修改既有 standalone 固定 `GET /api/v1/file/diff` pair、默认 `serve()`、
  `AppState`、CLI、MCP、Web、公开 OpenAPI/schema、索引格式/构建/查询/加载器
  行为、分页 session、管理端点、GC/删除、watcher 或部署。
- 不提供任意 revision 选择、pair discovery、磁盘 `CURRENT` 读取/写入、
  自动热切换、后台加载或 per-request 扩容；不重做 diff 计算。

`xref-index::search::SearcherPool` 仅新增 3 个只读 accessor
（`source_root`、`source_revision_metadata`、`workspace_repositories_metadata`），
暴露已加载到 `SnapshotData` 的不可变 manifest provenance，不触碰 SQLite
连接；既有 `snapshot_manifest_from_pool` 改用它们生成相同形状的 manifest
（既有固定 file-diff pair 输出不变），使双代准备阶段捕获两端 manifest 时
不需要任何 SQLite checkout。

## 公开的最小 ownership API

```rust
let pair = service.prepare_pair_request(old_pin, new_pin)?; // 有序、显式 pin
let response = service
    .execute_prepared_pair(pair, |new_searcher, pair| {
        // new_searcher: 仅 new 端的一次真实 checkout
        // pair: 借用的双端 captured identity + immutable manifests
        let _ = (new_searcher.snapshot_id(), pair.old_manifest(), pair.new_manifest());
        Ok(serde_json::json!({}))
    })
    .await?;
// response（及 response.body）存活期间 old/new 两端 owner 均保持
```

- `RetainedService::prepare_pair_request(&self, old_generation, new_generation)
  -> Result<PreparedPairRequest, RetainedServiceError>`：
  - 仅接受显式、非空、**原样（不 trim）** 的 `old`/`new` raw pins，走内部
    `RequestGenerationSelector::Pinned` 同一安全 generation 校验与
    `pool.snapshot_id() == pin` 字面校验；empty/空白/控制字符/`CURRENT`/`.`/
    `..`/路径分隔等返回既有 typed
    `Registry(InvalidGeneration)`；非驻留返回 `PinNotResident`；绝不 cold-load、
    不读 `CURRENT`/HEAD/worktree、不回落 default。没有 default selector。
  - **顺序捕获与线性化边界**：先捕获 old 的真实驻留 `Arc<SearcherPool>`，
    持有该 Arc 覆盖第二次 new 捕获窗口，再捕获 new；两个 `get_resident` 各自
    在 registry 锁下原子取得同一放开并立即放锁。没有全局原子 pair 快照，
    也不宣称“原子双代切换”；由于 generation/pool 不可变且两端均为精确 pin，
    并发 default CAS 或另一端加载不影响已捕获端点。任一失败时已捕获的 Arc
    随返回错误同步 drop，不会半边泄漏/新增队列/新增池/新增 reader lease。
  - **B/B 合法**：同一 pin 两次返回同一 `Arc<SearcherPool>` clone（同一 backing
    pool、同一 required #57 lease，不重复 lease）；方向原样保留，不自动交换。
  - 在 admission 前从两端已加载 pool 的不可变 snapshot metadata 捕获
    `old_manifest`/`new_manifest`（`root`/`source_revision`/
    `workspace_repositories` 同形），不读 `CURRENT`、不重读磁盘 manifest、
    不取得任何 SQLite checkout；因此即使 old 唯一连接被其他路径占用，准备和
    执行仍可只靠 new 端 checkout 完成。
- `PreparedPairRequest`（`Clone`/`Debug`，仅由本服务返回）：
  `old_generation/new_generation/old_snapshot_id/new_snapshot_id`、
  `old_manifest/new_manifest`、`same_backing_pool`、
  `old_available_connections/new_available_connections`、
  `old_has_reader_lease/new_has_reader_lease`。字段私有，不暴露可重新选择的
  selector；clone 只是同一 pool Arc/不可变身份与 manifest 的克隆。
- `RetainedService::execute_prepared_pair<T, F>(&self, prepared, f)`，其中
  `F: FnOnce(&Searcher, &PreparedPairRequest) -> Result<T, RetainedServiceError>`：
  - **owner 校验在 admission 之前**：foreign `RetainedService` 返回既有 typed
    `ForeignPreparedRequest`，零队列 entry/permit/closure/checkout，不触碰目标
    实例 admission/registry/pools；被拒绝 handle drop 时只释放其来源服务自己的
    外部 Arc clone。
  - 复用同一 bounded admission（`workers`/`max_queued_requests`/
    `queue_timeout`/`AdmissionMetrics`/`WaitGuard`/`PermitGuard`/
    `ExecutionGuard`）与 RAII：排队满 `QueueSaturated`、等待超时
    `QueueTimeout`、queued future drop 计入 queue cancelled；队列等待期间
    `PreparedPairRequest` 由 caller future 持有，取消时随 future drop。
  - blocking worker 持有自己 clone 的**两端** captured owner；只对 **new**
    pool 做一次 `acquire()`（无第二 SQLite checkout，B/B 单连接单 worker 不会
    self-deadlock）。checkout 后校验 `searcher.snapshot_id()` 精确等于 new
    pinned snapshot id（不符 typed `GenerationSnapshotMismatch`，计入
    never-started）；`acquire()` 无空闲连接返回 typed
    `NoIdleConnection { generation: new }`。old 端全程仅以 pool Arc +
    immutable manifest owner 保持，不 checkout、不占连接。
  - closure 收到 `&Searcher`（new 单次 checkout）与借用 `&PreparedPairRequest`
    （两端身份/不可变 manifest）；本票不实现 diff。
  - **取消/清理顺序**：worker 的 `PairWorkerLease` 在所有成功/closure error/
    panic unwind 路径按固定顺序 drop：先归还 new SQLite checkout，再 drop
    worker 的两端 endpoint owner，最后释放 admission permit（permit 最后，保证
    新 admitted 请求看不到尚未归还的 checkout）。caller future 在 worker 运行
    期间被 abort/drop 只释放 caller 侧 clone；真实 blocking worker 仍持有两端
    owner 直到 closure 结束并实际退出 cleanup，因此取消后 old 也不会被提前
    release。queued 取消尚未 checkout、不会 spawn worker；no-idle/snapshot
    mismatch 同样先清理所有权和 permit 且计入 never-started；closure panic
    捕获为 `ExecutionPanicked` 并计入 panic；closure error 保持 typed error；
    closure 成功后若 JSON 序列化失败返回 `Serialization` 并 drop 两端 owner；
    以上路径后 admission gauges 归零，无部分队列/执行/permit/checkout/owner
    泄漏。
  - 成功返回 `RetainedPairResponse<T>`（`value`、`body: Option<Vec<u8>>`、
    `old_generation/new_generation/old_snapshot_id/new_snapshot_id` 与对应
    accessors、`old_manifest/new_manifest`、`same_backing_pool`、可用连接/
    lease accessors）；JSON body 在双端 ownership 仍被持有时序列化，response
    drop 才释放两端 Arc/lease。response 存在时两代 pool 都保持引用；若 one
    side 为非默认代，`release_resident` fail-closed `PoolStillReferenced`；
    默认代明确返回 `CannotReleaseDefault`；容量满时 C 仍按现有 cap 被拒，
    直到 response/所有 holder drop 后才可释放非默认代并加载 C。未为双代
    请求永久 pin 新池或扩大容量。
- 仅复用既有 typed error 枚举（`ForeignPreparedRequest`、`PinNotResident`、
  `GenerationSnapshotMismatch`、`NoIdleConnection`、`QueueSaturated`、
  `QueueTimeout`、`QueueClosed`、`WorkerFailed`、`ExecutionPanicked`、
  `Serialization`、`Query` 与 `Registry(PoolRegistryError)`），没有新增公开
  HTTP/error code/schema 字段；旧单代 `PreparedRequest`/`RetainedResponse`/
  `execute_prepared`/history ownership/session 行为不变。

## 测试覆盖

新增真实集成测试 `crates/xref-server/tests/retained_service_pair_ownership.rs`
（5 项），使用真 Git A/B/C（distinct commits + manifest 独立 Git commit
oracle + C 后 dirty/untracked worktree + `CURRENT`=C）、真只读 SQLite
pools/required #57 leases、真 registry/admission/checkout RAII、真实屏障与
bounded timeout：

1. `pair_capture_manifest_oracle_default_switch_response_release_and_capacity`：
   A/B 有序 pair 的 snapshot/manifest commit 与 raw Git oracle 一致且非
   CURRENT C；default A→B CAS 后 pair 身份/commit 仍固定；执行只 checkout
   B（closure 内 old 可用连接=1、new=0）并序列化 JSON body；response held
   时 A `PoolStillReferenced`、B 默认 `CannotReleaseDefault`、C `CapacityExceeded`
   且零 C lease；drop 后 A 可 release、C 可 load/lease/release；随后 A/B pair
   先排队在 parked 单代 B worker 后面，期间 default CAS B→A，放行后 pair 仍按
   捕获的 old=A/new=B commit oracle 执行（CURRENT 仍 C、dirty 工作树无影响），
   两个 response 都 drop 后非默认 B 才可 release；索引/CURRENT/Git 树字节指纹
   不变。
2. `pair_b_b_same_pool_single_worker_cap1_without_double_checkout`：registry
   cap=1、每代 workers=1、service workers=1 下 B/B 合法复用同一 backing
   pool/lease（lease 数仍 1），单 worker 单次 checkout 成功（bounded timeout
   不会 double-checkout 死锁），response 同 pool、释放默认拒绝、C/switch 容量
   拒绝，指纹只读。
3. `pair_nonresident_half_leak_invalid_pins_direction_and_foreign_fail_closed`：
   old 非驻留（第一端）与 new 非驻留（第二端）均 `PinNotResident` 且零 load/
   admission/lease/Ref 泄漏（第二端失败后非默认 A 可立即 release）；空/空白/
   padded/`CURRENT`/控制/路径 pin `InvalidGeneration` 不 trim；反向 old=B/
   new=A 保持方向且 new searcher/manifest oracle 为 A；同根第二 `RetainedService`
   的 pair 交给目标实例返回 `ForeignPreparedRequest`，目标 admission/registry
   零变化、closure 0 次，source 外部 owner 已释放且其非默认 B 可 release。
4. `pair_running_cancellation_worker_holds_both_until_exit_and_errors_release`：
   worker barrier 阻塞后 abort caller future，真实 worker 仍同时持有 old/new
   （A release 仍 `PoolStillReferenced`、B 默认拒绝、gc-plan A/B 均
   `active_reader_lease`），放行并等 admission idle 后 A 可 release、C 可
   load；closure error/panic/实际 serde_json 序列化失败均 typed error、
   admission 归零、owner 可释放；queued cancellation abort 后等待中 pair 的
   old owner 随 future 释放（另一路 parked B 单代 worker 仍运行时可 release
   A）且 closure 0 次；指纹只读。
5. `pair_old_occupied_no_idle_new_and_queue_timeout_cancel_saturation`：
   old 唯一 checkout 被另一路占用时 prepare+execute 仍成功且只使用 new
   checkout；new checkout 被占用时 prepare 仍成功（不 checkout），execute
   typed `NoIdleConnection { new }`、never-started 计数 +1、closure 0 次、
   admission/owner 清理；bounded queue `max_queued=1` 下：
   一个运行 worker + 一个 queued waiter 时第三个 pair 立即
   `QueueSaturated { waiting:1, max_queued:1 }`；abort queued waiter 计入
   queue cancelled 且 closure 0 次；后续等待 `QueueTimeout { timeout_ms: 500 }`
   且 closure 0 次；放行后全部 admission 归零、非默认 A 可 release、指纹只读。

复现：

```powershell
cargo test --locked -p xref-server --test retained_service_pair_ownership -- --test-threads=1
```

## 明确未验证/后续范围

- pair HTTP adapter 的固定 old/new 配置、严格查询参数/错误 precedence/
  owned body/HEAD/RST/关闭与重启语义全部留给后续独立票；
- 真正调用 #80 `pinned_file_diff_for_snapshots` 计算 diff、输出 schema/预算
  不在本票；本票只保证 future closure 能取得 new `Searcher` 与两端 captured
  immutable manifests；
- 不宣称全局原子双代选择/切换：准备阶段是“old Arc 覆盖 new 捕获窗口”的顺序
  捕获，两端各自固定不可变 generation；不提供任意 revision/pair discovery、
  热切换、GC/删除、watcher 或部署。
