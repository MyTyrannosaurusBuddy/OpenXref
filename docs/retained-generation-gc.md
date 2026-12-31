# 保留代只读回收预演与本地 reader 租约（#34/#57）

`xref gc-plan` 是本地管理只读诊断命令，用于在删除任何保留 generation 前查看
当前依赖闭包和盘占用估算。它的可验证保证是**不创建、不修改任何文件**
（不删除/不改写 CURRENT、catalog、generation/segment/content pack、lease
目录，不创建 `.lock.sqlite`，不回滚 journal），也不会产生可执行清理清单：
结果始终标记 `diagnostic_only=true`、`safe_to_delete=false`、
`actionable_cleanup_list=false`，不执行删除/自动 GC/热切换。显式 retained
reader（`SearcherPool::open_generation` / `xref serve --snapshot <gen>`）会尝试
持有本地 advisory 只读租约；租约创建失败（例如索引目录只读）时 reader 仍正常
只读服务但不持租约，不阻塞读路径。诊断读取活跃租约并把对应 generation 及其
依赖闭包加入保护；租约目录不存在时如实报告
`active_reader_information.available=false` 与
`blocked_reasons` 中的 `active_reader_information_unavailable`，不声称已证明零
活跃 reader。**`available` 仅表示本地注册表扫描可用，从不表示活跃读者覆盖
完整**：advisory 租约可能因索引只读等原因创建失败而降级为无租约服务，因此
JSON 始终显式给出 `coverage_complete=false`、`unregistered_readers_possible=true`；
注册表存在时也仅报告观察到的 reader 下界，未注册 reader 仍可能存在。正常释放
后移除租约，异常退出后 OS 释放文件锁、遗留租约文件被视为 stale 而不保护任何
代，也不被诊断删除或自动清理。租约仅限本机文件系统 OS 文件锁，不是分布式锁。

## 用法

```bash
xref gc-plan -i /path/to/index --json
xref gc-plan -i /path/to/index --retain gen-A --retain gen-C --json
xref gc-plan -i /path/to/index            # 人读摘要
```

- `-i, --index <dir>`：索引目录（默认 `.xref`）。
- `--retain <generation>`：显式保护一个 retained root，可重复；不存在、非安全
  generation id 或无法验证时 fail closed。
- `--json`：stdout 输出单个机器可读 JSON；任何 fail-closed 错误 stdout 为空、
  stderr 输出原因、进程非零退出。

## 计算口径

1. 入口短 probe 校验索引未处于发布状态：`CURRENT.tmp` 存在、`.lock.sqlite`
   存在 pending journal（`.lock.sqlite-journal`），或 `.lock.sqlite` 被
   builder/import 的 `BEGIN EXCLUSIVE` 占用时 fail closed。lock 文件只用
   `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` 打开（**不用** `immutable=1`，
   保持 SHARED 协调），从不写盘/回滚 journal；遇到 read-only rollback /
   recovery 错误同样 fail closed。probe 后立即释放锁，后续扫描不持锁。
2. 读取并校验 `CURRENT`，要求所有 generation 目录均含合法 `manifest.json` 与
   `index.sqlite`、generation 等于目录名、`format == INDEX_FORMAT (22)`、合法
   `segments`/`doc_states`/`content.packs`；引用文件缺失、重复 pack id、不安全
   component、损坏 JSON 或缺失 generation 均 fail closed。整个 generation 扫描
   与依赖闭包计算**不持任何 SQLite 锁**，并发 `xref index`/`import-scip` 可正常
   取得写锁，不会因诊断被拒绝。
3. 扫描完成后、返回计划前做短窗口发布一致性复验：若 `.lock.sqlite` 存在，在
   其上开启只读事务（`BEGIN` + 读 `sqlite_master`，持有 SHARED 锁，不写盘），
   只比较必要指纹：`CURRENT` 原始字节、generation 目录集合、每个
   `manifest.json` 原始哈希、`index.sqlite` 长度与每个跨/同代依赖文件长度；
   同时检查 `CURRENT.tmp` 与锁文件存在性未变化（不在锁内解析 manifest JSON 或
   做整代 WalkDir）。正常写者若在复验窗口已持有 `BEGIN EXCLUSIVE`，复验因
   BUSY/LOCKED 拒绝；若在复验窗口尝试进入，会被 SHARED 锁挡住。CLI 使用
   `diagnostic_plan_guarded` 并持有 SHARED 锁直到 stdout 打印完成，避免“复验
   返回后、打印前写者发布”的 TOCTOU；任何失败都不产生部分 JSON（stdout 为空、
   非零退出）。若扫描开始没有 `.lock.sqlite`，诊断绝不创建它，途中出现锁文件、
   `CURRENT.tmp` 或指纹变化即拒绝（无锁文件时无法阻止未遵守锁协议的写者，属于
   已声明边界）。
4. 扫描 `.reader-leases/<generation>/*.lease`（只读，**不创建/不删除**）：
   - 目录不存在：`active_reader_information.available=false`（`registry_scan_available=false`）、
     `reason` 说明无法证明活跃 reader、`blocked_reasons` 加
     `active_reader_information_unavailable`（不假设零 reader）；
   - 目录存在：仅表示注册表可扫描（`available=true`、
     `registry_scan_available=true`），**不表示覆盖完整**：
     `coverage_complete=false`、`unregistered_readers_possible=true`，`blocked_reasons`
     加独立原因 `reader_registry_coverage_incomplete`（与缺失注册表的
     `active_reader_information_unavailable` 分流，不混用）。lease 文件由显式
     retained reader 创建后立即持有 OS 独占文件锁，路径/文件名编码
     generation、pid、lease_id，诊断不读取锁定文件内容（Windows 独占锁下另一
     句柄不可读）。`File::try_lock_shared` 返回 `WouldBlock` 视为活跃 reader；
     成功取得共享锁视为 stale（异常退出遗留，未持独占锁），计数
     `stale_leases_ignored` 后释放；探测其他错误、非法目录/文件名或活锁 lease
     元数据结构错误均 fail closed。
   - 活跃 reader 的 generation 加入保护集合，原因 `active_reader_lease`；
     正常 `ReaderLease` drop（含 `SearcherPool::open_generation` 释放）解锁并
     删除自己的 lease 文件与空目录。
   - 租约是 advisory：`SearcherPool::open_generation` 建租约失败时降级为无租约
     并照常只读服务（不拒绝 serve）；因此即使 `.reader-leases` 存在（例如另有
     其他代读者持租约或残留 stale 文件），诊断也只能列出已注册的活跃 reader，
     不能证明所有 retained reader 都持租约，也不能把未观察到注册的旧代描述为
     已确认可回收。`orphan_candidates` 每项固定 `diagnostic_only=true`、
     `reclaimable=false`；覆盖不完整时 `reason` 只能是纯观察描述
     `not_observed_in_reader_registry; coverage incomplete, unregistered readers may still hold this generation`，
     不使用“不可达”否定断言；只有未来具备覆盖完整保证（`coverage_complete=true`）
     时才允许恢复 `not_reachable_from_current_or_explicit_retained_roots` 表述。
5. 保护闭包根为 `CURRENT`、显式 `--retain` roots 与 `active_reader_lease`
   generation；沿每个受保护 generation 的 segments / content packs 传递跨代
   依赖（指向其他 generation 的 segment 文件或 pack 文件），将目标 generation
   加入保护集合并记录原因 `segment_referenced_by:<src>` /
   `content_pack_referenced_by:<src>`。跨代依赖会继续递归；同 generation 自引用
   的本地文件随该 generation 自身保护。
6. 所有不在保护闭包中的 generation 列为 `orphan_candidates`（附
   `diagnostic_only=true`）；每个 orphan 的跨代引用列在候选的
   `cross_generation_dependencies` 与顶层 `orphan_dependencies`（含
   `source_generation`、`kind`、`target_generation`、`file`、`bytes`、
   `target_is_protected`），即使目标受保护也可见。盘占用按 generation 目录内
   普通文件逻辑字节数求和，报告 `total_generation_bytes`、`protected_bytes`、
   `orphan_candidate_bytes`。

机器 JSON 关键字段：`schema_version=1`、`kind=openxref-retained-gc-diagnostic`、
`diagnostic_only`、`safe_to_delete=false`、`actionable_cleanup_list=false`、
`blocked_reasons`（按实际报告推导，非硬编码：lease 注册表不存在时加
`active_reader_information_unavailable`；注册表存在但仅 registry-only 扫描、
覆盖不完整时加独立的 `reader_registry_coverage_incomplete`（两者不混用）；
存在孤儿跨代引用时加 `orphan_cross_generation_dependencies_present`；存在
orphan 候选时加 `orphan_candidates_present`）、`current_generation`、
`retained_roots`、
`protected_generations[]`（`generation/reasons/bytes`，reasons 可含
`current`/`explicit_retained_root`/`active_reader_lease`/
`segment_referenced_by:<src>`/`content_pack_referenced_by:<src>`）、
`dependencies.{segments,content_packs}[]`（`kind/generation/file/bytes/referenced_by`）、
`orphan_candidates[]`（含 `reclaimable=false`、`diagnostic_only=true`、
`reason` 及 `cross_generation_dependencies[]`）、
`orphan_dependencies[]`、`disk_estimate`、`active_reader_information`
（注册表存在时 `{available:true, registry_scan_available:true,
coverage_complete:false, unregistered_readers_possible:true,
coverage_note:"...", active_readers, readers:[{generation,pid,lease_id}],
stale_leases_ignored, reason:null}`；不存在时
`{available:false, registry_scan_available:false, coverage_complete:false,
unregistered_readers_possible:true, coverage_note:"...",
active_readers:null, readers:null, stale_leases_ignored:null,
reason:"..."}`）、`note`。文本输出对应显示
`active_reader_information: available (registry_scan=available, coverage=incomplete, unregistered_readers_possible=true, active=N, stale_ignored=M, readers=[...])`
或 `active_reader_information: unavailable (coverage=incomplete, unregistered_readers_possible=true, ...)`。

### stale 租约清理责任与 `.reader-leases` 身份

- **谁清理、何时清理**：本切片没有自动清理（`gc-plan` 只读不删、reader 只清理
  自己的 lease 文件）。异常退出遗留的 stale lease 文件不会自行消失；由运维或
  后续受控 managed GC 在确认对应 generation 无活跃 reader 后清理（判断依据：
  `gc-plan` 中该 lease 仅计入 `stale_leases_ignored` 而非活跃 reader，且对应
  reader 进程已退出；活跃锁文件在 Windows 上也无法被正常删除）。观察
  `stale_leases_ignored` 计数即可判断是否积累。清理 stale 文件不属于诊断命令
  行为，也不得触碰仍被 OS 锁定的 lease 文件。
- **租约所有权清理边界**：`ReaderLease::acquire` 在创建、锁定并写入 lease 后，用打开句柄的真实文件身份验证可见路径仍绑定自己（Unix `dev+ino`，Windows volume serial + file index；不依赖可变 size/mtime）。只有证明绑定才返回成功；`Missing`/`Different`/`Unverifiable` 时关闭本次 fd 并换新唯一路径有界重试，且不删除不能证明归属的可见路径。正常 `Drop` 与 lock/write 错误清理也在持有原句柄并保持锁定时只删除已证明 bound 的路径，随后才尝试清理空目录；无法证明时允许留下可诊断忽略的 unlocked stale marker（计入 `stale_leases_ignored`）。该保证面向使用唯一 lease 名的本地合作读者，不声称防御外部恶意进程在验证与 unlink 之间替换 pathname 的竞态。
- **`.reader-leases/**` 不是索引载荷**：它只保存本地 reader 租约元数据，不属于
  任何 generation 的 manifest/content pack/segment，不参与 CURRENT 不变性或
  旧代内容哈希。`deploy/release/upgrade-rollback-smoke.py` 的 `tree_state()`
  已忽略 `.reader-leases/**`，retained reader 活跃期间不应把它误判为旧代被修改
  （当前门禁只用 `-i` 启动、不传 `--snapshot`，本身不会产生该目录）。

## 测试与实测

- `crates/xref-index/tests/retention.rs` **6/6 通过**（独立真实 fixture；含
  `reader_leases_protect_orphans_for_multiple_readers_and_ignore_stale_files`：
  多 reader 同代/跨代并存、lease 保护 orphan 及其依赖、逐个正常释放后候选
  恢复与字节清理、模拟异常退出 stale 文件被忽略且诊断不删除、CURRENT 字节
  不变；`reader_lease_acquisition_failure_degrades_without_blocking_retained_read`：
  `.reader-leases` 不可用时 `open_generation` 仍打开并读旧代内容、仓库零写入、
  损坏注册表 fail closed、无注册表诊断报 `active_reader_information_unavailable`；
  以及 `registry_present_with_degraded_reader_stays_observation_only`：
  注册表存在且另一 reader 正常持 lease，同时另一个 retained reader 降级无租约
  读旧代 → `coverage_complete=false`/`unregistered_readers_possible=true`、
  `blocked_reasons` 含独立 `reader_registry_coverage_incomplete` 而非缺失原因、
  orphan 候选只带纯观察 reason 与 `reclaimable=false`，CURRENT 字节不变）：
  - A 建库 → 仅修改 `a.c` 建 B，验证 B manifest 引用 A 的未变内容 pack 和 A
    的 trigram segment；复制 A 为 `gen-orphan-fixture` 孤立代；
  - 默认计划保护 B（`current`）与 A（跨代 segment/content_pack 引用原因），
    `gen-orphan-fixture` 仅出现在诊断 orphan 列表，**不误判 A**；依赖详情列出
    A 的两个文件及 `referenced_by=[B]`；盘占用满足
    `total = protected + orphan`；`--retain gen-orphan-fixture` 后该代也受保护且
    候选清空；计划前后索引目录所有文件（含 `CURRENT`）字节逐一相同；
  - fail closed：`CURRENT.tmp` 存在、`.lock.sqlite` 持有 `BEGIN EXCLUSIVE`、
    manifest format=999、损坏 JSON、缺失 manifest、缺失被引用 content pack、
    缺失被引用 segment、manifest generation mismatch、依赖 generation 不存在、
    非安全/不存在 retained root 均返回错误；`CURRENT` 未变化，恢复后可再次诊断。
- `crates/xref-index/src/retention.rs` 内置 **11 个 deterministic 并发一致性
  测试（Unix 含 1 个只读权限目录/锁文件测试）**：CURRENT 读完后的写者中途取得
  独占锁、扫描完成产出前写者取得独占锁均 fail closed；CURRENT 变化、真实
  `xref index` 在扫描中完成发布均 fail closed；扫描途中锁文件出现 fail closed
  且无锁文件时诊断不创建锁；manifest 状态变化 fail closed；扫描期间并发写者可
  正常取得 EXCLUSIVE 锁（诊断不持锁）；SHARED 稳定视图与 `diagnostic_plan_guarded`
  会拒绝并发 builder 的 `BEGIN EXCLUSIVE`，释放 guard 后 writer 才能进入；
  `.lock.sqlite-journal` 存在时 fail closed 且原目录逐字节不变；Unix 下锁文件
  0444 + 索引目录 0555 只读时诊断成功且不改任何字节。
- `crates/xref-cli/tests/retention_cli.rs` **3/3 通过**：真实 `xref gc-plan` CLI
  的 `--json`/文本/`--retain` 输出与状态、fail-closed（含 hot journal）时 stdout
  为空且非零、索引文件（含 journal）逐字节不变；CLI 输出期间持有最终 SHARED
  锁直到打印完成。
- `crates/xref-cli/tests/reader_lease_cli.rs` **1/1 通过**：
  `two_process_reader_lease_protects_old_generation_and_survives_b_publish` 使用
  真实 `xref serve --snapshot genA` reader 进程 + `xref gc-plan` 子进程 +
  本进程第二个 reader lease：A 持有旧代期间发布 B 后 A 仍读旧版本 `return 1`；
  诊断看到 2 个 active reader，genA 与指向的 orphan 均以
  `active_reader_lease` 受保护且无 orphan 候选；正常释放第二个 lease 后
  orphan 重新成为候选；kill A 进程（异常退出）后 OS 释放锁，诊断 active=0、
  stale_ignored>=1、orphan 仍为候选，CURRENT 字节全程不变。已在原生 Windows
  x86_64 本地实跑该测试；Linux/macOS 未单独复跑。

## 保证边界（三档）

1. **写者遵守 `.lock.sqlite` 协议且锁文件存在**：入口短 probe 后释放；扫描和
   依赖闭包不持锁；最终 SHARED 验证到 CLI stdout 打印结束（`DiagnosticPlanGuard`
   未 drop）期间持锁，因此输出结论与最终验证窗口一致，写者无法在复验与输出
   之间发布。写者在扫描期间可正常取锁，但若在最终窗口冲突或诊断期间完成了
   发布，诊断 fail closed（stdout 为空、非零退出），不输出过期结论。
2. **扫描开始时没有 `.lock.sqlite`**：诊断绝不创建锁文件；途中出现锁文件、
   `CURRENT.tmp` 或 CURRENT/generation/manifest/长度变化会 fail closed，但在最终
   存在性检查到 stdout 输出之间仍存在无法锁定的窗口（无锁可持）。
3. **外部写者不遵守 lock 协议**：只能依赖最终检查发现 CURRENT 字节、generation
   集合、manifest 原始哈希、`index.sqlite` 与依赖文件长度的变化；其它文件的
   原地修改不在保护范围。

## 限制

- 只做诊断，不执行删除、不做热切换、不创建自动 GC 任务；active reader lease
  仅保护显式 retained reader（`xref serve --snapshot` / `SearcherPool::open_generation`），
  普通 `serve`（CURRENT）不创建 lease；租约是本地 OS 文件锁 advisory 机制，
  建租约失败时 retained reader 降级无租约继续只读服务（不阻塞读路径），
  注册表不存在时诊断保守报 `active_reader_information_unavailable`，注册表
  存在时也仅表示注册表扫描可用（`coverage_complete=false`、
  `unregistered_readers_possible=true`，`blocked_reasons` 报
  `reader_registry_coverage_incomplete`），orphan 候选固定
  `reclaimable=false` 且 reason 只描述注册表观察；不适用于不持锁的外部进程/
  网络文件系统/分布式场景，任何 orphan 候选仍不是自动安全删除集合，删除仍需
  后续独立设计与保护。
- stale lease 文件当前不自动清理（只读诊断不能删除；避免误删并发状态），
  由运维/后续受控 GC 在确认无活跃持有者后手工清理；`stale_leases_ignored`
  暴露累积量。租约目录只影响显式 retained reader 的本地进程保护，不改变
  CURRENT/generation 字节，也不属于旧代载荷。
- **锁内指纹盲区**：最终验证只比较 manifest 原始哈希、`index.sqlite` 和依赖
  文件长度，不比较 sqlite/content pack/segment 内容哈希；因此**原地等长改写**
  （内容变了但长度与 manifest 不变）不会被发现。不做内容哈希是为了保持 SHARED
  锁窗口短；若需要更强一致性需单独立项讨论（如首尾块哈希），当前不提供。
- 盘占用是 generation 目录逻辑文件长度求和，不计算文件系统块分配、sparse/
  hardlink 差异，也不包含 `generations/` 之外的文件。
- 仅支持当前 `INDEX_FORMAT=22`；未知/旧/未来 manifest 结构直接 fail closed
  （format 21 及更早报 unsupported index format 并提示重建）。
- 不验证 SQLite/segment 内部内容损坏的全部可能（只校验结构和引用文件存在），
  不替代加载器校验，也不改变其它 retained serving 行为。
- 最终锁内指纹只比较 `CURRENT`、generation 集合、manifest 原始哈希、
  `index.sqlite` 与依赖文件长度，不比较内容哈希；扫描开始时若没有
  `.lock.sqlite`，诊断不会创建它，因此无法阻止一个完全不使用 builder lock
  协议的外部写者在最终检查与输出之间修改非 CURRENT 文件。
- 只读约束依赖 `SQLITE_OPEN_READ_ONLY`（不写盘）与 `NO_MUTEX`；遇到
  `.lock.sqlite-journal` 或 read-only rollback 直接 fail closed，不尝试恢复。
