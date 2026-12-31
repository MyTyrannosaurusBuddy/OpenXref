# 受控 retained generation 原子激活与手动回滚（#184 / #34）

`xref activate` 是本地管理员的显式 CURRENT compare-and-swap 操作：在指定
expected 与当前 CURRENT 精确匹配时，把一个**已存在且通过预检**的 retained
generation 原子设为 CURRENT。它不是构建、不是 SCIP import、不是服务热切换、
不是 GC/删除、不是部署编排，也不自动选择或回滚任何代。

## CLI

```powershell
# 未带 --apply：直接失败，不读取/不修改 CURRENT（不是 dry-run 框架）
xref activate -i .xref --expected-current gen-A --generation gen-B

# 显式 apply：仅当 CURRENT 精确等于 gen-A 时原子替换为 gen-B
xref activate -i .xref --expected-current gen-A --generation gen-B --apply

# 机器可读结果（失败仍走 stderr + 非零退出，stdout 为空）
xref activate -i .xref --expected-current gen-A --generation gen-B --apply --json
```

- `--expected-current` 与 `--generation` 都必填，必须是一个安全的单一路径
  组件（非空、无空白/控制字符、无 `/` `\` `:`、非 `.`/`..`/绝对路径、非保留名
  `CURRENT`）；**不 trim**，不做路径穿越/绝对路径解析，不存在隐式 CURRENT 或
  自动代选择。
- 成功文本输出旧/新 generation、`noop`、`pointer_updated` 以及明确事实：
  `running_readers_hot_reloaded: false`、`newly_started_readers_only: true`、
  `atomic_visibility_only: true`、`durable_across_power_loss: false` 和说明
  `only newly started readers using CURRENT observe the new generation`。
  `--json` 输出同内容的封闭对象
  `kind: "openxref-activate-generation", schema_version: 1, previous_generation,
  new_generation, noop, pointer_updated, atomic_visibility_only,
  durable_across_power_loss, running_readers_hot_reloaded,
  newly_started_readers_only, note`。
- 失败非零退出、打印错误且不改变旧 CURRENT；A→A（expected == generation ==
  当前次）是合法 no-op：仍执行目标预检，但**不创建 staging、不重写 CURRENT**，
  CURRENT 原字节保持不变。

## 原子性边界（诚实声明）

- 复用现有跨进程 `BuildLock`（与 `xref index` / `xref import-scip` 同一个
  `.lock.sqlite` SQLite exclusive 锁，不另造独立锁；对同时起跑导致的 SQLite
  `BEGIN EXCLUSIVE` 锁升级 livelock 做有界短重试以降低 zero-winner 概率，
  有限重试不承诺所有调度下必然进展；`activate` 锁内原子 expected 校验保证
  至多一次实际发布，持续被持有时仍有界失败，不等待持有者完成）；锁内读取
  CURRENT 并按字节精确比较 expected，预检目标，替换前再次读取 CURRENT 校验
  expected。
- 旧 CURRENT 一直保留到替换成功；先在 index 目录内用独占创建
  （`create_new`）生成自己的随机/唯一 staging 临时文件，再原子 `rename` 到
  CURRENT；失败/中断清理自己的临时文件，**不先删除 CURRENT**。
- 独占创建不会覆盖/追随未知 stale `CURRENT.tmp` 或同前缀 symlink；已有
  `CURRENT.tmp` 不会被当作自己的 staging 或改写。
- **只承诺原子可见性 + 失败前后状态清楚**：不做 `fsync`/目录同步，不宣称
  断电原子持久（`durable_across_power_loss: false`）。成功/失败都不重写
  pipeline、不修改 manifest/pack/segment/SQLite、不删除任何 generation/pack。

## 预检与信任边界

在锁内、替换前对目标 generation 执行只读预检：

- 目标目录必须是真实目录（拒绝 symlink）；`manifest.json` 与 `index.sqlite`
  必须是普通文件（拒绝 symlink/其他类型）；引用的 segment/content pack 代目录
  与文件同样拒绝 symlink/非普通文件；路径组件按现有 safe-component 政策检查，
  拒绝越界/非法路径。
- manifest 的 `generation` 必须等于目标、`format` 必须等于当前 `INDEX_FORMAT`；
  segment/doc_states/content 引用结构必须有效。
- 使用现有不可写 loader `Searcher::open_generation_immutable`（SQLite
  `mode=ro&immutable=1`）验证目标可真实打开：manifest/SQLite format、SQLite
  `meta.generation` 与文件身份绑定、segment 负载、content pack 存在与范围等；
  证明可打开固定 generation 而不是回落到旧 CURRENT。
- **WAL/SHM 视图与可读性一致性**：生产 reader 使用普通 SQLite READ_ONLY（会读取未
  checkpoint 的 WAL，并可能在缺少 sidecar 时创建 WAL/SHM），而不可写预检 loader
  使用 `mode=ro&immutable=1`（忽略 WAL）；为避免预检与实际 reader 判定不一致：
  - 锁内要求目标 `index.sqlite-wal` 不存在或为**零长度普通文件**（活跃只读
    reader 正常产生的空 WAL/SHM 可接受），非空未 checkpoint WAL、symlink/
    非普通文件或不可读元数据一律 fail-closed；不会运行 checkpoint 或写
    WAL/SHM。
  - 对存在的 WAL/SHM 做普通文件 + **实际只读打开/读取探针**（`File::open` +
    read，不写、不创建），不可读（例如 chmod 000）fail-closed。
  - 当 WAL 或 SHM 缺失时，普通 READ_ONLY reader 可能需要在该 generation 目录
    创建 sidecar；预检在当前有效本地用户下做真实 OS 访问检查（Unix 使用
    `access(W_OK|X_OK)`，Windows 使用目录 `FILE_ADD_FILE` 访问检查；不是仅读
    mode bits 或角色推断），不具备必需目录访问权限（例如 chmod 0555）则
    fail-closed，不创建任何探针文件。
  - 预检只保证**当前有效本地用户**；若服务进程以不同 UID 运行，其文件系统
    权限不在本地预检保证内，由部署方负责。
  - 替换前再次检查 expected 与上述 WAL/SHM/目录访问条件。
- 预检失败不会创建/修改 WAL/SHM、manifest、pack、SQLite 或 generation 文件，
  也不要求读取源代码工作区。**这是结构/可读性预检，不是逐字节全库语义校验**；
  不新增全量内容 hash 扫描、不构建索引、不触发自动 retention/GC。
- 未知/不存在的 index 路径不会被 `mkdir`；CURRENT 缺失、为空、损坏、非普通
  文件或 symlink 都会 fail-closed。

## Reader / 服务语义

- 已运行 `xref serve` 或已有 `Searcher`/`SearcherPool` **不做热 reload**：固定
  pin 的 reader/分页会话继续读取原 generation、不换针；新启动的默认 CURRENT
  reader/服务才看到新的 CURRENT。
- activation 不删除 generation/pack、不影响已有 pool/lease；`xref gc-plan`
  继续保护 active reader leases，旧代仍是只读保留资产。
- 本票只实现手动 CURRENT 激活/回滚；自动切换、驻留多池、GC 真实删除、崩溃
  持久化均未实现并明确留待后续。

## 验证覆盖

`crates/xref-cli/tests/activate_cli.rs` + `crates/xref-index/src/activate.rs`
单测覆盖：真实公开临时 Git A/B/C 固定索引（B 引用 A pack、dirty/未来 C 内容
隔离）、B→A 回滚时已有 pinned A/B server 与其固定 pin 历史分页继续原代、
新默认 CURRENT reader 与 raw Git/原始 blob oracle 一致、A→B 恢复、错 pin 409、
#57 reader leases/#34 gc-plan 回归、文件树/generation/pack 字节不变、
missing/corrupt manifest/错 SQLite binding/缺 pack/非法路径/symlink/无权限/
rename 失败负控、A→A no-op 原字节、真实跨进程 BuildLock 竞争（与真实
`xref activate`/`xref index`/`xref import-scip` 子进程）及真实并发
`xref activate` expected-current 竞态。Unix 非 root 真实权限 fixture 另覆盖
不可读 WAL(chmod 000)、不可读 SHM(chmod 000)、缺失 WAL/SHM 且 generation
目录只读(chmod 0555) 三组 fail-closed，以及恢复权限/可读 0444 空 WAL 正控下
activation 与正常 CLI search 成功。
