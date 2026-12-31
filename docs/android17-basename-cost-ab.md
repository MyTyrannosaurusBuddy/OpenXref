# Android17 固定快照 mount-owned basename 成本 A/B 测量（#280）

本切片只做测量与证据，不新增生产路由/API/Rust/Web/CLI/MCP、不改 schema、
index format 或生产默认。目标是在**同一个既有已授权 Android17 三仓 immutable
format22 artifact**（`103,033 files / 2,866,954 symbols / 19,139,032 refs /
3 mounts`）上复用固定双 SHA 构建，测量 #278 eager scoped basename 索引的
真实加载/常驻内存与查询成本，并对拍正确性、identity、selector probes、
K+1 截断与工作量等价。

## 当前状态：真实 Android17 测量被 preflight blocker 阻塞

2026-12-30 在本机（Windows 原生）检查了既有工作树、常见本地目录与已有
WSL 目录，**未发现** #146/#254 已授权的 103,033 files / 2,866,954 symbols /
19,139,032 refs / 3 mounts immutable artifact；既有 `.xref` 只是很小的无关
索引，未换语料、未重建索引、未 capture、未访问任何新私有环境或扩大权限。
因此：

- **真实 Android17 测量未执行**，没有伪造或替代的 Android17 性能/内存数字。
- 已按票交付可复现离线 harness、独立 library meter、严格 verifier、公开
  synthetic 正负控、测试与 CI gate；公开预检归档：
  `docs/data/android17-basename-cost-ab-280.preflight.json`。
- 预检状态：`status=blocked`、`blocker=authorized_android17_artifact_unavailable`、
  `blocker_detail_code=artifact_not_provided_or_not_found`、
  `measurement_executed=false`、`index_rebuilt=false`、
  `capture_performed=false`、`private_environment_accessed=false`、
  `new_permissions_requested=false`、`artifact_fingerprint_checked=false`。
- 预检仍记录了本机 headroom（主机空闲资源数值已脱敏；具体值以归档 JSON
  为准），`headroom_ok=true`；
  这只是主机空闲资源检查，不代表已验证 artifact 可用性。
- 预检 verifier：`python3 tools/bench-android17-basename-cost-ab.py --verify-preflight-report docs/data/android17-basename-cost-ab-280.preflight.json`。
- 后续在**已授权环境**把既有 immutable artifact 以只读方式可用后，可按本文
  命令重新执行真实测量；真实原始证据只留在授权环境，不进入 Git。

## 固定输入与双 SHA 构建

- baseline（#278 之前）：`f5a7ebbc1470a1c96875d220c4167b64d894de9d`
- candidate（#278 review 后）：`ef6fc9ad2625fa7683bac9f53893f736c8d6f211`
- 固定 artifact 要求：`CURRENT` 精确等于显式 `--snapshot` pin；generation
  `manifest.json` 为 `format=22`；manifest 聚合精确等于
  `{files:103033, symbols:2866954, refs:19139032, mounts:3}`，且
  `workspace_repositories` 是合法、受支持的 catalog（允许显式 capture
  selection）；SQLite `files` 行数与 manifest 一致，每个 mount 的最长段归属
  文件数与 manifest `repositories[].files` 一致。
- 基线/候选二进制均由 `--build-meters` 从两个**精确 clean commit**的临时
  clone 构建独立 library meter（release profile，`lto=thin`,
  `codegen-units=1`，`--locked`，baseline 无 `mount_scoped` feature，
  candidate 带 `mount_scoped` feature）。运行前读取 meter 内嵌
  `xref-index::build_info()`（`commit/version/dirty/index_format`）并要求：
  精确 commit、`dirty=false`、`version=0.1.0`、`index_format=22`、
  正确 variant；同时记录 meter 二进制 SHA-256，报告要求两侧 digest 不同。
  `--build-meters` 只修改其 `--out-dir` 私有目录内的临时 clone/构建产物，
  不修改生产源码、路由、API 或被测 artifact。
- 测量 meter 是独立工具 `tools/bench-android17-basename-cost-meter/`，只链接
  `xref-index` 的只读库入口
  (`Searcher::open_generation_immutable`、`directory_index_stats`、
  `file_basename_top_k`；candidate 启用 `file_basename_top_k_in_mount`)，
  不访问源文件、不写索引；不改变生产默认。

## 测量方法

### 1) Artifact 只读复用与 headroom preflight

- 先检查磁盘/内存 headroom（保守最低 1 GiB 可用磁盘 + 1 GiB 可用内存）；
  不足则 typed `resource_blocker`，不输出成功报告。
- authorized 模式要求 `--identity-index` 源 artifact 与
  `--baseline-index` / `--candidate-index` 两个只读副本 realpath 互异、
  非嵌套、无 symlink、immutable 文件不共享硬链接；三者 immutable 内容
  fingerprint（相对路径+size+完整 SHA-256，排除 transient SQLite shm）
  启动前必须完全一致，测量后源 artifact 与副本 fingerprint 必须保持不变。
- 不重建索引、不 capture、不主动 drop OS page cache、不调整服务/限额。

### 2) 统一外层交错 orchestrator、共同 unscoped 阶段与额外 scoped 阶段

- **统一外层 orchestrator**：synthetic 与 authorized 共用同一个外层循环
  （`execute_paired_measurement`），按固定 seed 生成的 pair schedule
  `[baseline,candidate] / [candidate,baseline] / [baseline,candidate]`
  逐个启动 **一个独立 meter 进程**，等待该进程退出后再启动下一个；不再
  先跑完整 baseline 再跑完整 candidate。`execution_index` 在真实 launch
  调用点按当前 transcript 计数器单调递增生成（0..5），`load_pairs`
  reader 的 `execution_index/reader_id/position_in_pair` 从该真实
  transcript 绑定，不按计划公式反推。报告 `launch_transcript` 仅含脱敏
  `execution_index/pair_index/position_in_pair/side/reader_id`，verifier
  强制校验长度/连续序号/每 pair 两侧各一次/严格等于固定交错 schedule；
  旧报告无 transcript、伪造顺序、非单调/重复/遗漏/错位均拒绝。
- **共同第一阶段 `paired_unscoped_common`（配对 load 唯一来源）**：每个
  pair 的 baseline 与 candidate 进程都只执行**逐字完全相同**的 unscoped
  warmup（1 轮）+ unscoped measured（每查询 20 次，冻结种子轮转）请求
  序列；两侧同 pair 工作序列在报告 `stage_contract` 中以脱敏 query
  sequence SHA-256 绑定并由 verifier 重算校验，任何 scoped 查询/负控混入
  该阶段都会失败。`load_pairs`、`load_summary`、load elapsed、RSS/PSS/
  峰值与 incremental stats 只来自这 6 个共同进程；两侧进程在进入实测前
  各自执行同一 warmup 口径（`warmup_scope` 明确记录）。
- **额外第二阶段 `candidate_scoped_extra`（不计入配对 load）**：在共同
  第一阶段**全部完成**后，另行启动 3 个明确标记为额外 stage 的
  candidate-only 独立 meter 进程，只执行 scoped warmup/实测与 typed 负控
  （不含任何 unscoped 请求）。它们有单独的 `extra_launch_transcript` 与
  `extra_stage_readers`（均标记 `paired_load_metrics_included=false`），
  不进入 `load_pairs/load_summary`，只提供单独报告的 scoped latency 与
  控制证据；`stage_contract` 记录两阶段边界、进程/查询计数与序列 digest。
  这避免 candidate scoped warmup/查询的 allocator/CPU cache 污染共同
  unscoped p50/p95，也避免额外 scoped 分配污染同进程 load/峰值内存。
- readiness 边界统一：进程内 `load_elapsed_ns` 从调用
  `Searcher::open_generation_immutable` 前到完成并取 `directory_index_stats`
  后；父进程另记录进程启动到 ready 行的 `process_ready_elapsed_ns`。
- 记录每进程 start/after-load/end 的 OS 观测内存：Linux 读取
  `/proc/self/status` 的 RSS/VmHWM/RssAnon 与 `/proc/self/smaps_rollup`
  的 PSS；Windows 通过 PSAPI 读取 WorkingSet/PeakWorkingSet/PagefileUsage，
  PSS 为 `null`；其他平台留空。RSS/PSS 是诊断观测，**不替代**增量依据。
- 记录完整 `DirectoryIndexStats`（总估算、basename 等既有字段及 candidate
  新增 `mount_basename_keys`、`mount_basename_file_links`、
  `mount_basename_estimated_heap_bytes`）；baseline 旧代码没有 scoped
  字段，报告为 `null` 并标记不支持。明确区分：这些是加载期内存容量
  **估算**，不是 RSS/PSS 实测。
- `incremental_build` 对拍：候选 `estimated_heap_bytes` 减 baseline 必须
  精确等于候选 `mount_basename_estimated_heap_bytes`（公共既有字段也必须
  一致）；scoped keys/links 必须等于独立 oracle 从冻结 SQLite + manifest
  计算出的 distinct `(mount, basename)` 数与 mount-owned non-empty-path
  文件数，明确 #278 eager build 覆盖所有合法 catalog 下 mount-owned 文件。
- OS page cache 不可控、未 drop：报告固定声明
  `os_cache_controlled=false`、`cache_state=os_page_cache_uncontrolled_warm_reused`、
  `cold_disk_claim=false`、`production_slo_claim=false`；不宣称冷盘、
  受控 warm cache 或生产 SLO。

### 3) 独立 SQLite/manifest oracle 与预定义查询集

- Oracle 只读打开冻结 generation 的 SQLite
  (`mode=ro&immutable=1`, `PRAGMA query_only=ON`) 与 `manifest.json`，不访问
  源文件，不调用 xref 查询 API。按最长 segment-boundary mount 归属与完整
  路径 UTF-8 字节序（同路径按 file id）独立计算 unscoped 与每 mount scoped
  期望行、truncated、work 与 selector binary-search probes（对有序 catalog
  每次 midpoint identity 比较计 1；显式 selection 先 search selected 再
  search catalog；空/非法/错 pin/无 catalog 错误 0 probes；unknown 错误
  受 `floor(log2 M)+1` 上界约束）。
- 查询计划在测量前依据 oracle 分布**独立预定义**，不按查询返回挑样：
  - `cross_mount_high_frequency`（跨仓同名且总量最高，测 limit 1/20/100）；
  - `cross_mount_low_frequency`（跨仓同名且总量最低）；
  - `single_mount`（仅单仓出现）；
  - `no_match`（确认 SQLite 中不存在的 literal basename）；
  - `exact_k` 与 `k_plus_1`：对 K=1/20/100 在分仓 bucket 中寻找已有恰好
    K / K+1 行情形；缺失的类别/limit 如实写入 `categories_missing` /
    `missing_detail`，不伪造。
- 公开报告不包含真实 basename、mount 名、pin、路径、行内容或项目名；
  mount 仅以按真实排序映射的匿名 `mount-a`/`mount-b`/`mount-c` 表示，
  查询只记录类别、limit、真实候选计数/跨仓分布与结果/工作量 SHA-256。
- 对拍契约：
  - unscoped：两边原 `file_basename_top_k` 结果行 digest、truncated、原始
    work 字段（算法、bucket_lookups、candidate_entries_accessed、
    path_comparisons、entries_returned）与 oracle 完全一致且两边等价；
  - candidate scoped：结果行、identity echo、truncated（恰 K=false，
    K+1=true，零命中=false）、selector probes、mount/bucket lookup=1、
    ownership_checks=0、candidate_entries_accessed<=K+1、
    path_comparisons=0、entries_returned 与 oracle 完全一致；
  - 负控：正确 pin 下错 pin 必须 typed `SnapshotMismatch` 且 probes=0；
    unknown mount 必须 `UnknownMount`（有 selection 时为
    `MountNotInCapturedSelection`）且 probes 在二分上界内；空 selector
    `EmptyMountSelector`、非规范 selector `InvalidMountSelector` probes=0；
    invalid limit 返回 `InvalidLimit` 且携带与成功查询相同的 selector
    probes。所有控制跨独立进程一致。

### 4) 查询延迟统计与证据建议

- 共同阶段每个独立进程先执行一轮丢弃 unscoped warmup（不计入统计），
  随后按冻结种子 `280280` 的确定性轮转顺序对每个 unscoped 查询执行 20
  次实测；3 对进程合计每侧每查询 60 个原始样本（>=20）。额外 scoped
  stage 的 3 个 candidate-only 进程同样各自先 scoped warmup 再实测 20 次/
  查询。顺序策略与阶段边界记录在 `measurement_policy` 与 `stage_contract`，
  原始样本不筛选、不只报最佳，负收益/噪声原样保留并在
  `query_distribution` 计数。公开预检报告也记录
  `intended_launch_schedule` 与 `intended_stage_order` 并由 verifier 校验。
- 中位数与 p95 使用 nearest-rank（lower median），verifier 从原始固定
  ns 样本独立重算；仅对两边都存在的相同 unscoped 查询比较 median/p95
  delta 与 ratio。scoped latency 单独报告且明确 `diagnostic_only=true`，
  不与不存在的 baseline scoped API 做伪对照，也不把库调用延迟冒充 HTTP
  或用户感知延迟。
- authorized 模式按固定规则给出是否继续 HTTP/Web 适配的证据建议：
  所有 controls 通过、每个 scoped p95 <= 2×同查询 max(unscoped 两边 p95)、
  candidate 中位 load <= 1.5×baseline、scoped heap 估算 <= 25% baseline
  estimated_heap_bytes 时才给
  `evidence_favors_continuing_http_web_adaptation`，否则给
  `evidence_does_not_establish_continuing_http_web_adaptation`（负结果如实）。
  synthetic 报告固定为 `synthetic_method_validated` / 不建议真实决策，
  verifier 拒绝将其当作 Android17 真实证据。

## 公开 synthetic 正负控

公开 synthetic 模式在临时目录生成确定性多 mount Git fixture（3 mounts：
父 `m-a`、嵌套 `m-a/tools`、same-prefix sibling `m-a2`，含高位 sibling/
嵌套 gitlink；387 个文件；fixture identity SHA-256
`6ce1bee7bf43565e3eae6328d8740088132b680021cd3022ba21ded716a6d067`），
用 clean release `xref` 建一次 format22 索引并复制两份独立只读 reader
副本；用精确 baseline/candidate SHA 构建的 meter 运行统一外层 orchestrator：
真实物理启动顺序为共同阶段 `baseline, candidate, candidate, baseline,
baseline, candidate`（AB/BA/AB，transcript execution_index 0..5），随后
才启动 3 个 candidate-only scoped extra 进程。测试用独立 Popen recorder
观察实际启动顺序/阶段与 `run_meter_process` 请求序列，断言同 pair 两侧
unscoped 请求逐条一致且额外阶段无 unscoped 请求（旧 `A,A,A,B,B,B` 及
候选共同阶段混入 scoped 的实现必须失败）。
它覆盖跨仓高/低频、单仓、无匹配、K=1/20/100、恰 K/K+1、最长 mount 归属、
错误 pin/未知/空/非法 selector、invalid limit 与全部公开 schema/负控。

负控测试覆盖（verifier 必须非零拒绝）：错误 pin/identity、错误 selector
probes/工作量/候选数、错误 truncation（恰 K/K+1）、fixture identity/file
count/seed/aggregate、错误 A/B（side/variant/commit/digest/mode/claim）、
错误 SHA/dirty build、伪造派生统计/直方图/样本数/load 对/hash、旧报告
缺失 launch transcript、非交错/非单调/重复遗漏/错位 transcript、reader
execution_index 与真实 transcript 不一致、额外 stage 混入 paired load/
unscoped 查询、stage contract 序列 digest 篡改、私有路径/字段泄漏、冷盘/
受控 warm/SLO/HTTP 声称、把 scoped latency 当 baseline scoped 对照、错误
tool/meter source 绑定、preflight 报告伪造测量/泄漏/错误 blocker/错误
intended schedule。

## 命令

```bash
# 1) 构建精确 SHAs 的 release library meters（离线/已缓存 crates 也可用；需要 git 历史）
python3 tools/bench-android17-basename-cost-ab.py --build-meters \
  --baseline-sha f5a7ebbc1470a1c96875d220c4167b64d894de9d \
  --candidate-sha ef6fc9ad2625fa7683bac9f53893f736c8d6f211 \
  --out-dir <NEW_PRIVATE_METER_BUILD_DIR>

# 2) 公开 synthetic smoke（外部临时输出；拒绝覆盖）
XREF_BIN="$PWD/target/release/xref" \
XREF_BASENAME_COST_METER_BASELINE="<...>/baseline-meter" \
XREF_BASENAME_COST_METER_CANDIDATE="<...>/candidate-meter" \
python3 tools/bench-android17-basename-cost-ab.py --fixture synthetic \
  --xref-bin "$PWD/target/release/xref" \
  --baseline-meter "<...>/baseline-meter" \
  --candidate-meter "<...>/candidate-meter" \
  --out <NEW_PUBLIC_SYNTHETIC_REPORT_JSON>
python3 tools/bench-android17-basename-cost-ab.py --verify-report <NEW_PUBLIC_SYNTHETIC_REPORT_JSON>

# 3) 公开正负控测试（CI package 同一命令）
XREF_BIN="$PWD/target/release/xref" \
XREF_BASENAME_COST_METER_BASELINE="<...>/baseline-meter" \
XREF_BASENAME_COST_METER_CANDIDATE="<...>/candidate-meter" \
python3 tools/test_bench_android17_basename_cost_ab.py -v

# 4) 本地 preflight（无既有授权 artifact 时按 blocker 退出 2，写出脱敏报告）
python3 tools/bench-android17-basename-cost-ab.py --preflight \
  --out <NEW_PREFLIGHT_JSON>
python3 tools/bench-android17-basename-cost-ab.py --verify-preflight-report \
  docs/data/android17-basename-cost-ab-280.preflight.json

# 5) 授权环境真实 Android17 A/B（只读复用既有 immutable artifact；不重建/capture）
python3 tools/bench-android17-basename-cost-ab.py --fixture authorized \
  --identity-index <EXISTING_IMMUTABLE_SOURCE_ARTIFACT> \
  --baseline-index <EXISTING_READONLY_COPY_BASELINE> \
  --candidate-index <EXISTING_READONLY_COPY_CANDIDATE> \
  --snapshot <PRIVATE_FIXED_PIN> \
  --baseline-meter <CLEAN_BASELINE_SHA_METER> \
  --candidate-meter <CLEAN_CANDIDATE_SHA_METER> \
  --work-dir <NEW_PRIVATE_WORK_DIR> \
  --out <NEW_TREE_EXTERNAL_PUBLIC_REPORT_JSON> \
  --private-out <NEW_TREE_EXTERNAL_PRIVATE_EVIDENCE_JSON>
python3 tools/bench-android17-basename-cost-ab.py --verify-report \
  <NEW_TREE_EXTERNAL_PUBLIC_REPORT_JSON>
```

## 本地实跑事实（2026-12-30，Windows 原生）

- 精确双 SHA meter 经 `--build-meters` 从本地仓库历史成功构建：
  baseline `f5a7eb...`（meter SHA-256 见当次运行）、candidate `ef6fc9...`
  （meter SHA-256 见当次运行），内嵌 build_info 均为 `dirty=false`、
  `index_format=22`、正确 variant。
- 公开 synthetic 方法验证实跑通过（`status=passed`）并被 verifier 独立
  复核：fixture 387 files / 3 mounts；共同阶段 6 个进程每侧每查询 60
  unscoped 样本（load_pairs reader warmup=12、measured_unscoped=240、
  measured_scoped=0、controls=0），额外 scoped 阶段 3 个 candidate-only
  进程（warmup=36、measured_scoped=720、controls=5）不计入
  `load_pairs/load_summary`；实际物理启动顺序经独立 Popen recorder 核实为
  `baseline,candidate,candidate,baseline,baseline,candidate` 后接 3 个
  `candidate_scoped_extra`，`launch_transcript` execution_index 为
  0..5、`extra_launch_transcript` 为 0..2；同 pair 两侧 unscoped 请求
  序列完全一致且额外阶段无 unscoped 请求。6 个类别与 K=1/20/100
  exact/K+1 全覆盖；oracle counts
  `total_files=387, mount_owned=387, distinct_pairs=15`；候选
  `mount_basename_estimated_heap_bytes=5727`、`estimated_heap_bytes` 增量
  `=5727` 且与 baseline 公共字段一致（该数字只验证方法/小 fixture，不是
  Android17 或 AOSP 规模结论）；wrong-pin/unknown/empty/invalid/limit
  控制与 36 scoped 查询 probes/行/截断全部对拍通过；公开报告不含私有路径/
  项目名/真实 basename/mount 名。
- 公开正负控测试 `tools/test_bench_android17_basename_cost_ab.py` 覆盖
  上述全部负控（verifier 独立拒绝）及真实 Popen 启动顺序/请求阶段隔离
  recorder 检验。
- **真实 Android17 测量未执行**：本机没有既有授权 103,033/2,866,954/
  19,139,032/3 mounts artifact；未重建/未换语料/未访问新私有环境。
  真实测量需在授权环境按上面命令复跑，原始私有证据只留授权环境。

## 限制

- 真实 Android17 证据当前为 **preflight blocker**，不是可用的 Android17
  性能/内存结论；queries/synthetic 结果只验证公开方法与 verifier。
- 授权 artifact 缺失时绝不使用其它语料或重建索引冒充；真实说明与证据以
  `docs/data/android17-basename-cost-ab-280.preflight.json` 为准。
- 测量为同机 local loopback 之外的**库层进程内观测**（不算 HTTP/用户感知/
  生产 SLO）；OS page cache 不可控且未 drop，不宣称冷盘或受控 warm。
- `DirectoryIndexStats` 是容量估算而非 RSS/PSS；RSS/PSS 仅诊断，PSS 在
  Windows 不可取为 `null`；实际内存/负载随机器、平台、并发与缓存状态变化。
- 固定的三仓 artifact 与合成的 387 文件 fixture 都不代表完整 Android17/
  Soong/部署或通用 SLO；synthetic 不得当作真实 A/B 或适配决策证据。
- 公开报告/归档不含私有源码、路径、项目名、mount/basename、pin、host/
  coordinates 或可逆内容；真实原始证据仅留在授权环境，不入 Git。
