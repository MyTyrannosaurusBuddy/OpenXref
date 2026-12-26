# 有界驻留代 reader pool registry 与内存默认代切换（#185 / #34）

本票只新增**进程内 library 层的 bounded retained-generation reader pool
registry 与显式内存默认代 compare-and-swap**；不接公开 HTTP 路由、不开管理
HTTP、不开自动 watcher、不改磁盘 `CURRENT`、不修改默认 `xref serve` 行为、
不做 GC/删除、不做真实部署。它在 #57 required reader lease 与 #184 受控
retained generation 基础上，为下一票“显式服务内路由与 session ownership”
提供最小可独立验收的池驻留与默认代切换原语。

## Library API

入口在 `xref_index::pool_registry`（并从 `xref_index` 根重新导出）：

```rust
use std::sync::Arc;
use xref_index::{RetainedPoolRegistry, RetainedPoolRegistryOptions};

let registry = RetainedPoolRegistry::with_default_options(index_dir)?;

// 一次性初始化进程内默认代 A；目标完成既有 SearcherPool 加载校验并取得
// #57 required reader lease 后才发布默认指针。
let pool_a = registry.initialize_default("gen-A")?;

// 显式 pin A（已驻留时复用同一 Arc<SearcherPool>，不重建 pool/lease）。
let pinned_a: Arc<xref_index::search::SearcherPool> =
    registry.pin_generation("gen-A")?;

// 显式 in-memory default CAS：仅当当前默认精确等于 expected 才切到 B。
let report = registry.switch_default("gen-A", "gen-B")?;
let default_b = registry.default_pool()?;

// 仅当该非默认驻留 pool 没有外部 Arc/PooledSearcher holder 时成功释放
// registry 自己的引用；外部 holder 存在时 fail-closed 返回 PoolStillReferenced，
// 不让仍存活的 pool 脱出容量账本，也不会提前释放其 #57 lease。默认代不可
// 直接 release。
let released: bool = registry.release_resident("gen-A")?;

// 资源/审计计量（快照，point-in-time）。
let status = registry.status();
```

提供的显式本地操作：

- `RetainedPoolRegistry::new(index_dir, options)` /
  `with_default_options(index_dir)`：绑定**一个已存在的固定 index root**；
  所有操作只使用该 root，没有任何方法接受请求级 root，也不读取或写
  `CURRENT`，不存在自动版本选择或隐式 fallback。root 不存在/非目录在构造时
  拒绝，且不创建目录。
- `initialize_default(generation)`：一次性初始化默认代；已初始化后再次调用
  返回 `AlreadyInitialized`（即使同代）；若默认尚未初始化但该代已被显式
  `pin_generation` 驻留，则直接接管同一 `Arc`，不重复加载或新建 lease。
- `pin_generation(generation)`：显式安全 pin 并返回 `Arc<SearcherPool>`；
  已驻留直接复用（同一 `Arc`，无额外加载/lease），未驻留则做一次有界
  cold load，不改默认指针。外部持有的任意 `Arc` clone 或 `PooledSearcher`
  都让该 pool 与其 #57 reader lease 在 registry 析构后继续存活，并使
  `release_resident` fail-closed（保持 resident/容量/lease 不脱账）。
- `get_resident(generation)` / `default_generation()` / `default_pool()`：
  只读查询；未驻留返回 `None`/typed 错误，绝不回落或隐式加载另一代。
- `switch_default(expected, target)`：显式默认代 CAS，详见下节。
- `release_resident(generation)`：在**同一个 registry 锁临界区**内完成
  “从 resident map 取出 `Arc` → 原子 `Arc::try_unwrap` → 失败则原样
  `insert` 回 map 并返回 typed `PoolStillReferenced { generation,
  strong_references }`；成功则持有解包出的 `SearcherPool` 值 → 锁内同步
  `drop(pool)`（关闭真实 SQLite 连接并释放 #57 lease）→ 才返回
  `Ok(true)`/释放锁”。因此：
  - 存在外部 `Arc` clone 或 `PooledSearcher` holder（都持有强 `Arc`）时
    `try_unwrap` 失败并原子恢复 map 条目，resident/连接/默认指针/lease/
    gauges 不变，捕获的 Weak upgrade 竞态也会作为外部强引用被同一检查捕获；
    `PoolStillReferenced.strong_references` 计 registry 侧引用（失败返回的
    `restored` 在重新插入前仍持原 map 的强引用）加外部强引用数；
  - 即使仅存在 `Weak`，`try_unwrap` 一旦成功就会使所有旧 `Weak` 永久失效
    （之后 `upgrade()` 返回 `None`），旧池无法被“复活”；失败/成功两种竞态
    顺序都由真实索引 barrier 单测覆盖；
  - 实际 pool/SQLite/lease drop 在 registry 锁内完成，其他 cold load / 同代
    admission 在锁释放前无法观察或复用已归还的容量槽位，不存在
    “remove 后解锁、旧连接尚未关闭却被新加载占用额度”的窗口；也不需要额外
    retired/releasing 槽位，drop 异常 unwinding 时 map 已移除且
    poison-tolerant `lock_state` 不会永久卡住容量。
  拒绝时递增审计计数 `release_still_referenced_rejections_total`。调用方先
  drop 所有权强引用 holder 再重试即可成功释放并腾出容量；没有“退役但脱出
  账本”的 live pool，也不提供 force-release。默认代返回
  `CannotReleaseDefault`，未驻留返回 `Ok(false)`。
- `status()`：返回资源计量与审计计数；`ResidentPoolStatus.workers` 是配置的
  每代只读 SQLite 连接容量（注意现有 `SearcherPool::workers()` 返回的是当前
  idle 连接数，registry 不直接把它当容量；容量来自构造 options），
  `available_connections` 是当前空闲连接数，
  `strong_references` 是 registry map 加外部 holder 的 `Arc` 强引用数。
  `status()` 在 registry lock 内采样（`SearcherPool` 的 idle lock 不会回看
  registry），不创建采样临时 `Arc` clone，因此不会干扰并发
  `release_resident` 的原子 `try_unwrap` 判定；并发下仍只是 point-in-time
  观察。
  `has_reader_lease` 表示该 pool 是否持有 required reader lease；
  `total_sqlite_connections`/`reserved_sqlite_connections` 统计与容量检查使用
  同一组 resident + loading 槽位，任何仍存活的 registry-created pool 都在账本
  内。

### 安全 generation/pin 校验

所有 `generation`/`expected`/`target` 参数在接触锁或磁盘前校验，不 trim、
不做路径解析：

- 非空；不含空白或控制字符（`trim() == s` 且无 `char::is_whitespace()` /
  `char::is_control()`）；
- 不是保留名 `CURRENT`（不把内存默认代与磁盘指针混淆）；
- 必须是单个 safe path component：拒绝 `.`/`..`、`/`、`\`、`:`、NUL。

不满足返回 typed `PoolRegistryError::InvalidGeneration`，不改任何指针、资源
或审计计数。

## 资源上限（固定、可配置、可测）

| 配置/常量 | 默认 | 硬上限 | 说明 |
| --- | --- | --- | --- |
| `max_resident_generations` | `2`（A+B） | `4` | 允许范围 `1..=4`；`1` 时目标切换会被容量拒绝，默认 `2` 支持 A/B 常驻且 C 容量拒绝 |
| `workers_per_generation` | `1` | `4` | 每代 `SearcherPool` 拥有的只读 SQLite 连接（现有 `SearcherPool::open` 的 worker 数；不是后台线程，当前 pool 不创建后台 worker 线程） |
| `max_resident_generations * workers_per_generation` | `2` | `8` | 硬上限 `HARD_MAX_TOTAL_SQLITE_CONNECTIONS`；超过硬上限的 options 直接 `InvalidOptions` |

- 每代驻留 pool 精确拥有 `workers_per_generation` 个只读 SQLite 连接；
  总驻留连接数为驻留代数 × workers，最多等于配置上限（且不超过硬上限 8）。
  容量占用以真实 live pool 生命周期为准：外部 `Arc`/`PooledSearcher` 持有
  非默认 pool 时 `release_resident` 原子 `try_unwrap` 失败并拒绝，不能把仍
  存活的 pool 从账本移除后再 cold load 新 pool；只留 `Weak` 时 `try_unwrap`
  成功并使旧 Weak 永久失效，实际 drop 完成前 registry 锁保持占用，其他
  admission 不能提前复用额度。因此显式 release/re-pin 循环、并发
  release/load、仅持 `PooledSearcher` 或 Weak upgrade 竞争都不能把实际可
  checkout 的 SQLite 连接推过硬上限。最终外部所有权 holder drop 后成功
  release 才归还槽位与连接配额。
- 冷加载在 registry lock **之外**调用现有
  `SearcherPool::open_generation_with_required_lease`；同时为在途加载预留
  一个 generation 槽位与连接数（`reserved_sqlite_connections`），因此并发
  cold load 也不能让驻留/预留总量超过 `max_total_sqlite_connections`。现有
  `SearcherPool` loader 在冷加载过程中会短暂打开一个校验用只读连接并在返回前
  释放；随后才安装 `workers_per_generation` 个驻留连接。它是一个短暂加载
  成本，不是额外常驻连接或后台 worker。
- 每次 cold load 计入 `load_attempts_total`、成功/失败与 `load_discarded_total`，
  并记录墙钟微秒 `cold_load_duration_micros_total` / `_max`（包含现有
  `SearcherPool` 校验、required lease 获取与连接池建立）；`DefaultSwitchReport`
  明确 `target_loaded_cold` 与 `target_reused_resident`。
- 不提供无界缓存、自动 eviction/LRU、等待队列或逐请求新建整个 pool：
  已驻留 generation 总是复用同一 `Arc` 和 lease；容量满立即返回可审计的
  typed `CapacityExceeded`（附 `resident_generations`、`loading_generations`、
  `max_resident_generations`、`workers_per_generation`、
  `max_total_sqlite_connections`）。

## 并发与 CAS 语义

- registry mutex 只保护内存状态转换（默认指针、resident map、loading 集合、
  审计计数）；所有 `SearcherPool` 加载、lease 获取和 drop 都在锁外。每个在途
  冷加载分配唯一 reservation id 并由 RAII `LoadingSlot` guard 持有到状态转换
  完成之后：正常路径在仍持有 registry 锁时按自己的 reservation id 移除槽位
  并 disarm guard，因此旧 guard 之后绝不会误删同名 generation 的后继
  reservation（ABA 安全）；panic unwind 时 armed guard 取得 registry 锁（不
  持锁调用 Drop，poison-tolerant），仅当槽位仍属于自己 reservation id 时移除
  并 `load_failures_total += 1`，保留默认/resident/lease，让
  `reserved_sqlite_connections` 回落。失败/竞态 discard 的未发布 pool 的真实
  连接与 lease 先完成 drop，之后才释放其 loading 槽位，不会在丢弃旧 pool
  期间开放同名/容量槽位给新 cold load。
- 同一 generation 并发加载：已有在途加载时返回 typed
  `LoadInProgress`（`loading_generations` 可见；带 busy 计数）；不阻塞等待、
  不重复加载。并发加载不同 generation 各自占用一个预留容量槽位，受总上限约束。
- `initialize_default`：仅第一次成功发布默认；并发两个 initializer 时，先完成
  者发布默认，后完成者丢弃自己未发布的 pool（随之释放它自己的 lease），返回
  `AlreadyInitialized`；默认指针与 resident 集合不被后者改变。
- `switch_default(expected, target)`：
  1. expected 与当前默认必须精确相等（不 trim、不变量/不做隐式选择）；不等
     立即返回 `ExpectedDefaultMismatch`（`actual: Option<String>`），不加载。
  2. `target == expected` 是合法 no-op：返回 `noop=true`，不重载/不改指针，
     只记 `switch_noop_total`。
  3. 目标已驻留：在同一锁内原子更新默认指针并返回 `Arc` clone，不重新加载、
     不新建/替换 lease；A→B→A 在两者均驻留期间复用原 pool（同 `Arc`）。
  4. 目标未驻留：锁外完成完整目标验证（现有 `SearcherPool` generation loader：
     manifest/format/segment/content pack/SQLite binding/readiness）与 required
     #57 lease 获取，再在锁内**第二次**校验 expected 仍等于当前默认后才发布
     默认指针；若期间默认已被其他 CAS 改变，目标不会发布，未发布的 pool 被
     discard 并释放它自己的 lease，返回 `ExpectedDefaultMismatch`。
  5. 目标加载失败（缺 manifest/损坏 manifest/缺 pack/损坏 SQLite/错 SQLite
     binding 等）返回 `LoadFailed`，旧默认与资源表保持不变；只增审计失败/尝试
     计数。
- 失败不变量：失败操作保持默认指针、resident 集合、loading 集合（失败后清理
  为空）、驻留/预留连接 gauges 不变；对应的失败/拒绝审计计数
  （`load_failures_total`、`load_discarded_total`、
  `load_in_progress_rejections_total`、`capacity_rejections_total`、
  `expected_mismatch_rejections_total`）递增以支持可审计失败。`load_attempts_total`
  在进入加载时递增。
- 已有显式 pin 的 `Arc<SearcherPool>`/`PooledSearcher` 永不因默认代切换而
  改针：A→B 后旧 A reader 仍读 A，新 `default_pool()` 才读 B；A→B→A 也复用
  原 A pool，不会隐式重新 pin 任何外部 reader。只有在没有外部 holder 时成功
  `release_resident` 后再次 `pin_generation` 同一代才是一次新的 cold load
  （新 pool/新 lease），这是显式重新获取，不是默认 fallback；存在外部 holder
  时 release 被拒绝，该代继续驻留并计入容量。
- 默认代不可被 `release_resident` 释放，保证默认指针始终指向已驻留 pool；
  需要替换默认只能通过成功的 `switch_default`。显式释放非默认代（且无外部
  holder）后无需主动回收/删除，留待后续票评估。

## Reader lease 与旧代存续条件

- registry 所有加载都走 `SearcherPool::open_generation_with_required_lease`，
  即复用 #57 required reader lease 并 fail-closed：lease 获取失败会让整次
  cold load 失败为 `LoadFailed`，不会生成无 lease 的驻留 pool。其他调用方原有
  `SearcherPool::open_generation` 的 advisory 降级行为不变。
- registry 驻留的旧默认代不会因切到新默认代而自动释放：它的 resident 引用与
  #57 lease 一直存在。存在外部 `Arc` / `PooledSearcher` holder 时
  `release_resident` 返回 `PoolStillReferenced` 并保持 resident/容量/lease；
  只有外部 holder 全部 drop 后再次 release 成功，才会 drop registry map 的
  最后一个 pool 引用并让 `ReaderLease::drop` 按现有协议解锁、删除 lease 文件/
  空目录。若直接析构 registry，外部 holder 仍继续持有自己的 pool 与 lease，
  并在 gc-plan 中受保护。
- `xref gc-plan` 继续观察 `.reader-leases/<generation>/*.lease`：持有中的 A/B
  pool（无论来自 registry 还是外部 `Arc`）都会以 `active_reader_lease` 保护
  对应 generation 及其依赖闭包；registry 不删除任何 generation/pack，也不调用
  GC。lease 注册表最终为空后，`gc-plan` 按既有协议报告
  `active_reader_information.available=false`（不声称零未注册 reader）。

## 磁盘副作用与信任边界

- **不读/不写 `CURRENT`**：`CURRENT` 字节在初始化、pin、切换、回滚、容量拒绝、
  加载失败和 registry 析构全过程保持不变；registry 是纯进程内状态，不把内存
  默认代持久化到磁盘，进程重启后默认未初始化。
- **不写 manifest/segment/content pack/主 `index.sqlite`**：不创建 staging、不
  重命名/轮转 generation、不 checkpoint、不删除任何文件、不构建索引、不读取
  源码工作区。
- 允许的既有协议副作用仅有两类：
  1. #57 `.reader-leases/<generation>/*.lease`（正常创建/释放租约）；
  2. 现有只读 SQLite reader 可能在 generation 目录产生/更新正常只读 sidecar
     （例如 `index.sqlite-shm` / `index.sqlite-wal`；在 Windows 上实测可观察到
     `index.sqlite-shm`）。这是 `SearcherPool` 既有 `Store::open`
     `SQLITE_OPEN_READ_ONLY` 行为，本票不改生产 reader；除这两类 SQLite
     sidecar 与 `.reader-leases` 外，generation 树其余文件（含主
     `index.sqlite`、manifest、segment、pack）字节必须不变。
- 目标验证复用现有 `SearcherPool` loader 与 SQLite binding 校验并加 required
  lease；本票不新增 #184 那种面向磁盘 `CURRENT` 激活的写侧预检策略，也不改变
  HTTP/CLI/MCP/transport/默认 serve 的任何代码路径。

## 明确不宣称 / 未实现

- 不接公开 HTTP 路由、不开管理 HTTP 开关、不提供任何 HTTP/DOM 热切换；不把
  本 registry 接入 `xref serve` 或 watcher。
- 不验证/不宣称分页 session 跨代路由、跨进程共享默认代、生产部署、自动驻留
  管理、自动 eviction、GC/真实删除、断电容错或默认代持久化。
- 不宣称运行中的默认 serve 会自动看到内存默认代变化；默认 serve 仍是启动时
  固定一代，只有本 library registry 的 `default_pool()`/`default_generation()`
  观察进程内默认指针（且已有 reader/pin 永不换针）。
- 下一票再评估显式服务内路由与 session ownership。

## 验证覆盖

- `crates/xref-index/src/pool_registry.rs` 单元测试（11 项）覆盖：options 默认/
  硬上限/非法值与缺失 root 不创建目录；真实 `SearcherPool` 加载的同代并发
  typed busy 与加载预留容量；失败初始化/非法 pin 保持空 registry 与审计计数；
  初始化竞态丢弃失败方 pool 与其 lease；冷切换第二次 expected 校验失败丢弃
  未发布目标而保留新默认；`initialize_default` 接管既有显式 pin 不重载；
  resident 复用、外部 `Arc` 存在时 `release_resident` 原子 `try_unwrap` 拒绝
  并保持 resident/容量/lease、外部全部 drop 后 release 成功并清理 lease、
  status strong reference 精确计数；真实加载路径 panic unwind 时 RAII
  `LoadingSlot` 清除 loading 槽位（default/resident 不变、attempts 已计、
  success 未计、failure 计数与 reserved 回落、容量不永久泄漏、同代重试成功）；
  确定性 barrier 测试旧失败操作的 disarmed guard 不会删除同名 generation 后继
  reservation（后继 typed busy、容量仍占、结束后计数/lease 正常）；确定性
  release barrier 测试覆盖（a）Weak upgrade 在 `try_unwrap` 前胜出 → map
  原样恢复/typed `PoolStillReferenced`/容量不释放/随后 drop 外部强引用 release
  成功且旧 Weak 失效；（b）`try_unwrap` 先胜 → 旧 Weak 永久失效、release drop
  尚未完成时 C 冷加载与同代重 pin 都被 registry 锁阻塞、drop 完成后才入账/加载
  新池并在统一容量内，lease 正确清理。并发测试的加载暂停/cleanup pause/release
  暂停/加载 panic 钩子仅 `#[cfg(test)]` 用于驱动真实 `SearcherPool` 路径
  （不是 mock pool），按 index root+generation 匹配。
- `crates/xref-cli/tests/pool_registry_cli.rs` 真实公开临时 Git A/B/C 测试
  （4 项）覆盖：
  - B 的 manifest 引用 A 的 content pack、C 引用 B pack；dirty worktree 与未来
    C 内容隔离；使用真实 `SearcherPool` 的 `read_file`/search 与 raw Git blob
    逐字节/标记对拍；
  - A 持 `PooledSearcher` 暂停时从另一线程并发 A→B 切换、旧 A 恢复仍读 A、
    新默认 B；A/B 显式 pin 复用同 `Arc`；B→A→B 合格回滚复用驻留 pool；
    noop、wrong expected、C 因默认 2 容量超限拒绝（不因 C 是磁盘 `CURRENT`
    而隐式加载）；
  - 外部 A reader 存在时 `release_resident(A)` 以 `PoolStillReferenced`
    fail-closed 且 A 继续驻留/计入容量/lease 保留；析构整个 registry 后外部
    A/B reader 继续读取且 lease 保留，`xref gc-plan` 以 `active_reader_lease`
    保护 A/B；逐个释放最后持有者后 lease 清理、`gc-plan` 回到 registry
    unavailable；
  - 真实 2 代 ×4 workers（硬上限 8）容量反例：A 外部 Arc 持有 + release/re-pin
    4 轮与并发 release refusal/pin 16 轮均不产生新 pool/连接/lease、A 始终
    驻留计满 8 连接、第 5 个 acquire 为 None、C admission 容量拒绝；仅
    `PooledSearcher` 持有也拒绝 release；drop 全部外部 holder 后 release 成功
    归还 4 连接/lease，C 可加载占满 8；drop registry 后外部 B holder 继续持
    有 lease，最后 drop B 才清理；
  - 损坏 manifest、损坏 SQLite、真实缺失 pack、错 SQLite binding 均经
    `pin_generation` 与 `switch_default` 双入口失败，旧默认/指针/gauges 保持，
    失败/尝试审计计数递增，无坏代 resident/lease；随后有效切换到 B 正常；
  - 3 槽配置下 A/B/C 常驻并发两 CAS 32 轮（barrier 起跑）：每轮恰一个成功
    一个 `ExpectedDefaultMismatch`，无冷加载/lease churn/容量超限，最终默认等于
    winner；`workers_per_generation=2` 时真实 pool 恰有 2 个 SQLite 连接、
    A+B 总连接 4 且 C 容量拒绝；
  - 全程 `CURRENT` 与 generation 树（除允许的正常只读 SQLite sidecar 外）
    字节不变。
- 本地 Windows 实跑命令与结果：
  - `cargo test -p xref-index --lib pool_registry::tests:: -- --test-threads=1`
    → **11 passed**；
  - `cargo test -p xref-cli --test pool_registry_cli -- --test-threads=1`
    → **4 passed**；
  - `cargo clippy --locked --workspace --all-targets -- -D warnings` → 通过。
- 真实 Linux/Windows/macOS CI 由 `.github/workflows/ci.yml` 与
  `.github/workflows/ci-macos.yml` 运行；CI 取消不视为通过，实际结果以对应
  提交 SHA 的 CI run 为准。
- 后续服务内固定代请求选择与单文件历史会话 ownership 基础见
  `docs/retained-service-ownership.md`（#188；仍不接默认 `AppState`/公开
  HTTP 路由/token 协议）。
