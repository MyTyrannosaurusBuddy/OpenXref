# 固定快照 mount-owned 精确 basename Top-K（#278，仅库层 API）

> 真实固定三仓 Android17 的成本 A/B harness、preflight blocker 与限制见
> [`android17-basename-cost-ab.md`](android17-basename-cost-ab.md)（#280）。

本切片在 `xref-index` 库层增加 **opt-in、显式固定 `snapshot_id` pin 与 canonical
exact mount 字面选择**的精确 basename Top-K 入口，复用 #86/#87 的单次 basename
bucket + K+1 算法与 #272 的 immutable workspace mount catalog / 最长段边界
ownership。它不改变既有 `file_basename_top_k` 的接口、结果、排序或工作量；不新增
HTTP/CLI/Web/MCP/context 接口、query-language、磁盘索引格式或全树重建要求，也不
扩展其它文件名模式、符号/refs/UI 或跨项目功能。

## API 与导出

```rust
Searcher::file_basename_top_k_in_mount(
    &self,
    snapshot_id: &str,
    mount: &str,
    basename: &str,
    limit: Option<usize>,
) -> Result<BasenameMountTopKPage, BasenameMountQueryError>
```

类型从 `xref_index::search` 导出（也经 crate 根部重导出）：

- `BasenameMountTopKPage { snapshot_id, mount, basename, limit, entries, truncated, work }`
- `BasenameMountTopKWork`：查询工作量计数；
- `BasenameMountQueryError`：typed 失败关闭错误；
- `entries` 复用既有 `BasenameEntry`（`file_id/path/lang/size/mtime`）；
- 默认 limit 复用 `DEFAULT_BASENAME_LIMIT = 20`，硬上限
  `MAX_BASENAME_LIMIT = 100`，最大 basename 字节数 `MAX_BASENAME_BYTES = 4096`；
  非法 limit/basename 返回 typed 错误，不 clamp/不猜测。

`BasenameMountQueryError` 变体：

- `SnapshotMismatch { requested, loaded }`：显式 `snapshot_id` 与当前 loaded 固定
  快照不精确相等（空、padded、`CURRENT` 字面、旧/新错误 pin 均拒绝；不读 CURRENT）。
- `EmptyMountSelector`：空 mount selector；
- `InvalidMountSelector { mount, reason }`：非规范相对 mount 路径（绝对路径、反斜杠、
  空段/`.`/`..`、控制字符、`:`、超长等）；
- `WorkspaceMountCatalogUnavailable { reason }`：快照没有明确
  `workspace_repositories` catalog（普通单仓/legacy/unknown）；
- `UnsupportedWorkspaceMountCatalog { reason }`：catalog/selection 畸形、不支持、
  重复、文件计数不一致或 provenance 不安全；
- `UnknownMount { mount, selector_validation_probes }`：规范化 selector 不在该快照
  catalog 中（project name、非 mount 子目录、未 trim/大小写不同、NFC/NFD 不同拼写
  等都不匹配）；携带对已排序 `catalog.mounts` 的真实 binary-search 比较次数；
- `MountNotInCapturedSelection { mount, selector_validation_probes }`：显式 capture
  selection 快照中不在捕获的 `selected_mounts` 内；携带对已严格升序的
  `selected_mounts` 的真实 binary-search 比较次数（此时不再探测 catalog）；
- `InvalidLimit { limit, max, selector_validation_probes }`、
  `InvalidBasename { message, selector_validation_probes }`、`MissingMetadata
  { file_id, selector_validation_probes }`：复用 #86 校验规则 / metadata 失败关闭，
  并携带其前面 selector validation 已实际执行的 probes；
- `selector_validation_probes()` 方法可直接读取任意错误携带的真实 selector
  identity 比较次数；`SnapshotMismatch`、`EmptyMountSelector`、
  `InvalidMountSelector`、`WorkspaceMountCatalogUnavailable`、
  `UnsupportedWorkspaceMountCatalog` 在 mount identity 比较前返回，方法返回 0。

校验顺序为：显式 snapshot pin → mount selector/catalog/selection → limit →
basename；例如错误 pin 优先返回 `SnapshotMismatch`，空/非规范/未知/未捕获 selector
优先于 limit/basename 校验。`resolve_mount_scope_selector` 共享 resolver 对
`catalog.mounts`（catalog 解析时已排序）和严格升序的 `selected_mounts` 改用
binary_search（不再按字典序 `iter().any` 线性扫描），#272 `MountOwnedSearchError`
与 #273 selector 预校验的 typed 错误变体/消息/优先级保持完全不变；只有 #278 的
`BasenameMountQueryError` 暴露实际 probe 计数。所有错误请求在任何源读取或候选
访问之前失败，不回落未筛选结果、CURRENT、live Git 或工作树。

**拒绝路径的 selector 工作口径**：空/非规范路径在 mount identity 比较前拒绝，
selector probe = 0；路径规范校验只线性扫描 `O(len(mount))` 字节（不计入 identity
probe）。无/不支持/畸形 catalog 与错 pin 同样 probe = 0。未知 mount 与 subset 外
mount 的实际 probe 数由上述字段/方法给出，并满足严格上界：单次 binary_search 对
M 个有序 mount 至多 `floor(log2 M) + 1` 次 identity 比较，因此 unknown 至多
`floor(log2 M) + 1`，subset 外至多同样的上界，subset 内成功挂载点合计
`selected_mounts` + `catalog.mounts` 两次 binary_search（各至多
`floor(log2 M) + 1`）。不进行线性 M 扫描。

## 匹配、排序与 ownership

- pin/selector 语义：`mount` 是 loaded manifest `workspace_repositories.repositories[].mount`
  中一个规范化相对 mount 的精确字面身份；保留真实空格、Unicode、`+`、`%` 和
  NFC/NFD 差异，不 trim、不 normalize、不做大小写重写。复用 #272 catalog 校验
  （允许父/子嵌套，拒绝重复/畸形/计数不一致/不支持 provenance）与显式 capture
  selection。
- basename 语义与原 `file_basename_top_k` 完全一致：精确匹配最终路径段；区分大小写，
  不 trim、不做 Unicode NFC/NFD 归一化，`%`/`_`/`*` 均为普通字符；空、含 NUL/路径
  分隔符 `/` `\` 或超过 4096 字节拒绝。
- ownership 复用 #272 `workspace_mount_owner` 的最长段边界规则（`path == mount` 或
  `path` 以 `mount + "/"` 开头，最长 mount 胜出）。父 mount 不吞嵌套 mount，同前缀
  sibling 不互归，同名 project 不混淆，非 Git mount 按 catalog 正常归属；未归属任何
  catalog mount 的 root 文件不属于任何 selector。
- 结果按完整规范化 UTF-8 路径字节序升序（file id 破平），仅在该 mount owned 文件内
  取前 K；单个 `K+1` scoped lookahead 决定 `truncated`（恰 K 为 false，K+1 为 true）。
  不在 global Top-K 后过滤：即使全局 Top-K 全落在其它 mount，scoped 仍返回该 mount
  的完整真实 Top-K。
- basename 排序/路径比较全部在加载期完成；查询不读取文件内容、live 源文件/Git/
  工作树。只读已加载 immutable metadata；移走整个 live workspace 后结果仍一致。

## 工作量、内存与构建影响

**查询期**（`BasenameMountTopKWork`）：

- `selector_validation_probes`：公开入口先执行的 mount selector validation 中
  **实际 mount identity 比较次数**（每次 binary-search 迭代计 1）：无 subset 的
  full catalog 只有 `catalog.mounts` 一次 search；显式 capture selection 先 search
  `selected_mounts` 再 search `catalog.mounts`，两者相加；no-hit 成功查询报告与
  同 mount 命中查询相同的真实 probes。每文件路径规范化校验的 `O(len(mount))` 字节
  扫描不计入该 identity probe 字段；
- `mount_scope_lookups = 1`、`bucket_lookups = 1`：一次 outer mount map 查找与一次
  scoped exact-basename bucket 查找（无论 bucket 是否存在都计一次）；
- `ownership_checks = 0`：最长段边界 ownership 在快照加载构建 scoped 索引时一次
  性解析，不在查询期逐候选检查；
- `candidate_entries_accessed`：实际读取的 scoped file-id 行数，含单个 K+1
  lookahead，严格 `<= limit + 1`；无该 mount 的匹配 basename 时为 0；
- `path_comparisons = 0`：scoped bucket 已在加载期按完整路径预排序；
- `entries_returned`：实际返回条数。

因此公开入口的查询成本必须分开计账：`O(len(mount))` 路径规范校验 +
`selector_validation_probes` 次二分 mount identity 比较（full ≤ `floor(log2 M)+1`，
subset 成功 ≤ `2*(floor(log2 M)+1)`，unknown/subset 外 ≤ 单次上界）+ 两次 hash-map
lookup（平均 `O(1)`，不计入 selector probes）+ 最多 `K+1` 次 scoped 行读取 +
零查询期 ownership/path 比较；不会扫描其它 mount 或同一 basename bucket 的其它
mount 行。这里不把整个公开入口简称为“O(K)”，也不忽略 selector validation 的两/
一次二分搜索。拒绝路径在 selector/catalog/limit/basename 阶段即失败，没有 bucket
查找或候选读取；其中未知/未捕获错误的实际 identity probes 记录在 typed error
字段/方法中，空/非规范/无 catalog/unsupported/错 pin 为 0。

**加载期构建与常驻内存**：当快照有合法 #272 mount catalog 时，
`PathDirectoryIndex::from_files_with_mounts` 在加载已有 snapshot metadata 时额外
执行：每个非空路径对排序后的 catalog mounts 做最长段边界查找（按路径段数调用
binary search；每个文件的查找次数取决于路径深度与 `log2 M`，不是简单的无条件
`O(F)` 断言）和按 `(mount, exact basename)` 分组；随后对每个 scoped bucket 内
file id 按完整规范化路径排序（所有 bucket 排序总成本上界为 `O(F log F)`，实际
取决于各 bucket 大小与分布）。无 catalog/legacy/unsupported 或普通单仓不构建任何
scoped bucket（额外为 0），既有 unscoped 查询不受影响。该索引是纯内存派生结构，
不修改磁盘格式、不要求重建既有 generation；加载已有 snapshot 即生效，但会带来
额外的加载时间与常驻内存。

`DirectoryIndexStats` 新增并计入 `estimated_heap_bytes`：

- `mount_basename_keys`：distinct `(mount, basename)` scoped bucket 数；
- `mount_basename_file_links`：scoped bucket 中 file id 链接总数（每个 mount-owned
  non-empty-path 文件一个）；
- `mount_basename_estimated_heap_bytes`：outer mount map + inner basename maps +
  cloned key strings + id vector capacities 的容量估算（不是 RSS 实测）。

## 测试与本地实报

- `crates/xref-index/tests/mount_basename_top_k.rs`：真实 `.repo` 多 Git mount
  fixture（同名 `shared/project`、父 `a` / 嵌套 `a/tools` / sibling `a2`、
  含空格/Unicode/`+`/`%` 的 NFC/NFD mount 名称、NFC/NFD/大小写/`+`/`%`/空格
  basename、固定 A/B commit SHA）；用 `git ls-tree -r -z --long --full-tree` raw
  物料 + 独立最长 mount ownership oracle 校验精确顺序/字段/计数/truncation；
  覆盖 K=1/20/100、恰 K/K+1/无命中、全局 Top-K 全在其它 mount 负控、嵌套/前缀/同名
  project 隔离、explicit capture selection、无 catalog 普通单仓 unscoped、错/空/
  padded/CURRENT pin、错误/畸形 catalog、A/B pin + dirty worktree/CURRENT 回滚不漂移、
  移走 live workspace 后成功/错误请求均只依赖已加载快照；并验证空/非规范/未知/
  未捕获/无/不支持 catalog/错 pin/limit/basename 拒绝路径的 probe 字段或 0 口径。
- `mount_cardinality_10_to_1000_reports_real_bounded_selector_probes`（集成测试）：
  同一 3 个真实 mount 固定 25 个 `k.c` 文件分布（父 `a` / 嵌套 `a/child` /
  尾部 `zzz-tail`），用 manifest 合成 cardinality 10 / 1000（及 500 selected 的
  subset）catalog，固定 scoped K=20：验证父/嵌套/尾部/空零文件 mount 成功工作的
  `selector_validation_probes` 真实且满足 `floor(log2 M)+1`（subset 为两次搜索）；
  尾部与 unknown 请求在 10→1000 时实际 probes 为 `3→9`（上界 `4→10`，远小于线性
  M），subset 500 尾部选中为 `16`、父 `18`、subset 外 `9`（上界 `18`）；no-hit 与
  同 mount 命中 probes 相同，limit/basename 错误携带相同 probes，空/非规范/错 pin
  为 0；测试输出诊断行实报上述 probes。
- `crates/xref-index/src/tree_index.rs` 模块单测
  `basename_mount_top_k_100k_matches_oracle_with_bounded_work_and_memory`：10,000 与
  100,000 内存 metadata 合成 corpus（固定 scoped target K，非所属 `shared.c`
  比例约 86.96% → 99.70%，另有无关 filler），与独立 ownership/路径排序 oracle 对拍；
  验证 `candidate_entries_accessed` 始终为 `<= K+1` 且随非所属比例/total 增大不变、
  scoped work 在 10k/100k 完全相同、global Top-K 全落其它 mount、以及
  `DirectoryIndexStats` 键/链接/heap 字段增长；测试输出包含 10k/100k
  `base_build_ms`/`scoped_build_ms`、`scoped_mount_heap`/`scoped_total_heap` 实报。
- 本地实跑（Windows 原生；Linux 通过 WSL Ubuntu 补充；macOS 由常规 workspace CI
  覆盖）一次调试构建实测（时间随机器/负载变化，不是性能承诺）：
  - 10k：`total=10000 target_shared=150 other_shared=1000`（非所属比例
    `0.8696`），`base_build_ms≈104.2`、`scoped_build_ms≈125.8`，
    `base_heap=3,110,754`、`mount_keys=8,613`、`mount_links=10,000`、
    `mount_heap=1,069,131`、`scoped_total_heap=4,179,885`。
  - 100k：`total=100000 target_shared=150 other_shared=50000`（非所属比例
    `0.9970`），`base_build_ms≈1499.5`、`scoped_build_ms≈1888.0`，
    `base_heap=27,992,690`、`mount_keys=49,613`、`mount_links=100,000`、
    `mount_heap=5,373,619`、`scoped_total_heap=33,366,309`。
  - 两档固定 scoped query 的 `candidate_entries_accessed` 完全相同（K=1/20/100
    分别 2/21/101；最大 101）；该低层 scale 单测直接调用 scoped 索引并注入
    `selector_validation_probes=0`（公开 API 的非零真实 probe 由上面的 cardinality
    测试覆盖），`K=20` work 为
    `{selector_validation_probes:0, mount_scope_lookups:1, bucket_lookups:1,
    ownership_checks:0, candidate_entries_accessed:21, path_comparisons:0,
    entries_returned:20}`；global unscoped top-1 落在
    `a other/shared/00000/shared.c`。这些合成数字只验证
    该 scoped 索引的候选访问与内存/构建开销，不代表也不外推到完整 AOSP 全树。

```powershell
cargo test --locked -p xref-index --test mount_basename_top_k
cargo test --locked -p xref-index --lib basename_mount_top_k_100k -- --nocapture
cargo test --locked -p xref-index
cargo fmt --all -- --check
cargo clippy --locked -p xref-index --all-targets -- -D warnings
```

## MCP 薄适配扩展（#303）

既有只读 MCP 工具 `openxref_files_basename`（#253，仍为第 22 个工具、总工具数
仍 27，不新增 tool/capability key，不改本库入口、生产 HTTP、索引、CLI、Web、
context）新增 optional literal string `mount`，薄映射 #300 scoped
`GET /api/v1/files/basename`：

- schema closed，仅新增 `mount: {"type":"string"}`（无 `minLength`/`maxLength`）；
  present null/boolean/number/array/object、未知字段等结构问题本地 typed 400
  零 GET；任何字符串（含空/NUL/Unicode/空格/`+`/`%`/超长）原样一次
  percent/form 编码，按 `snapshot_id, basename, optional limit, optional mount`
  顺序恰一次 GET，不 trim/casefold/NFC 归一化；pin/selector/catalog/selection/
  limit/basename 业务语义与 typed 错误由 #300 后端权威。
- 无 mount 时原五字段响应/validator/排序/错误完全兼容；显式 mount 时校验闭集
  七字段 `snapshot_id/mount/basename/limit/files/truncated/work`、echo、路径
  顺序/末段 basename、segment-boundary mount 前缀 scope、truncated/K 耦合和
  8 字段 work 固定常量/精确计数关系（`candidate_entries_accessed ==
  truncated ? limit+1 : entries_returned`、`entries_returned == len(files)`、
  正 `selector_validation_probes` 等），不暴露 `file_id/total/cursor/complete`。
  薄 adapter 没有 catalog，不能独立证明最长前缀所有权或精确 probes，禁止声称
  已证明；真实固定 Git/catalog 对拍在
  `crates/xref-cli/tests/mcp_files_basename_mount_serve.rs`（A/B 多 mount、
  subset、Unicode BMP+supplementary、NFC/NFD/空格/`+`/`%`、raw `git ls-tree
  -r --long --full-tree` path/size oracle、global K 被其他 mount 占满、K/K+1/
  nohit/default20/max100、旧 pin/dirty C/CURRENT、legacy/plain/unsupported/
  unknown/uncaptured、空/非法/重复/超长 query、旧 server 五字段 mock、
  malformed mock、虚构作者/邮箱脱敏、本地非法零 GET/合法恰一 GET）。
  Rust validator 与 Python #300/#229 helper 共用
  `tools/fixtures/files-basename-mount-validator-parity.json`（15 正控/61
  负控）；官方锁定 SDK 1.27.0 当时为 27 tools、112 checks（新增
  `files_basename_mount` 与
  `files_basename_mount_local_validation_and_typed_errors`；#306 起当前为
  116 checks）；历史 22–27 tool
  档位保留。不声称 Android17 性能（#280 仍阻断），不扩 scope 到其他搜索模式。

## 限制

- 仅支持已有明确合法 `workspace_repositories` mount catalog 的固定快照；普通单仓、
  legacy/unknown、畸形/不支持 catalog 返回 typed 错误，不回落未筛选/catalog。
- selector 只接受已捕获的精确规范化 mount identity；不解析 project name、不选
  mount 内子目录/文件、不猜测未捕获 mount。
- 仅新增此 exact basename mount filter 库入口及共享 selector validator 的有序
  binary-search 修复；HTTP/CLI/Web/MCP/context、其它 filename 模式、符号/refs/UI、
  query 语言、跨项目搜索、热切换、GC、生产配置或授权语义均不在本切片；无磁盘格式
  变化或全树重建。selector 校验的 identity probes 仅计二分比较，路径规范化仍为
  `O(len(mount))` 字节检查。
- scoped 索引在有效 catalog 快照加载时引入额外内存/构建开销（与 owned 文件及
  `(mount,basename)` 组合数量成正比，详见 `DirectoryIndexStats`）；不宣称 RSS 或
  全 AOSP 性能结论。
