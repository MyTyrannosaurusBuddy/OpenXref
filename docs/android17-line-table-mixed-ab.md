# Android17 固定三仓行表优化混合读 A/B 验证（#254）

本票只做一件事：在**同一个既有已授权固定 Android17 三仓 immutable format22
artifact** 上，用两个**已冻结的 clean locked static-musl release 二进制**
（baseline #177 前基线 `27f9d019f19f4f19e4c65d229ce2e5752c94c0f5` vs candidate
#175 行表阈值优化 `c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3`），复用同一份
既有 #164 冻结混合负载（12 light queries + 1 heavy search，3 warm measured
repeats，轻/重并发、轮数、上限与 deadline 不变），做同机真实 A/B：

- 检验 #175 行表延迟优化在**混合重读负载**下是否降低重读成本；
- 观察是否改善或至少保持轻读隔离（`mixed/solo light` 延迟比）；
- **不强制正收益**：结论可以是 `no_mixed_improvement_measured`，但测量必须有效；
- 明确 **#177 的单读收益不等同于混合负载收益**，绝不外推。

本工具不改生产 Rust 代码、不改 index/schema、不改 #164/#169/#171/#177 既有
脚本或归档报告 bytes、不新建 capture、不重建/复制新 index（只复用既有只读
副本）、不改服务/端口/配置/部署、不自行关票。

新增文件：

- `tools/bench-android17-line-table-mixed-ab.py`：可复现 mixed A/B harness、
  严格公开报告 allowlist/verifier 与 synthetic/authorized 两模式；
- `tools/test_bench_android17_line_table_mixed_ab.py`：公开真 Git fixture
  A/B、错 pin、假交叠、缺失 ID、A/B 标签交换、终态/partial 误计、时间统计
  重算、allowlist/私密泄漏负控与旧归档字节不变测试；
- `docs/android17-line-table-mixed-ab.md`（本文档）；
- 授权环境实跑公开报告归档为
  `docs/data/android17-line-table-mixed-ab-254.results.json`（详见文末实跑结果）。

## 固定输入与身份

- **公开精确代码提交与真实二进制身份**：
  - baseline `27f9d019f19f4f19e4c65d229ce2e5752c94c0f5`：
    clean locked static-musl release xref，`binary_sha256 =
    06c404cc381881e0b59794551ca6d0865a072956e9e9bf8036f76e8f3672a7f3`；
  - candidate `c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3`：
    clean locked static-musl release xref，`binary_sha256 =
    7c21df94759a021d8c096ee032f3783f1c8cd13aa067d545a0b655ba78f25e67`。
  - 两侧均要求 `build-info`：`version=0.1.0`、`dirty=false`、
    `index_format=22`、精确 commit；xref 文件必须为 x86-64 static ELF（无
    `PT_INTERP`）、无 glibc markers、有 musl marker；provenance 必须为严格
    `openxref-build-provenance-v1`（`target=x86_64-unknown-linux-musl`、
    `profile=release`、`cargo_locked=true`），其 `binary_sha256` 精确等于对应
    side 实际二进制 SHA-256。动态/glibc/dirty/错提交/错 SHA/错 provenance
    均 typed 失败，不以其他构建顶替。
- **既有 immutable artifact 与只读副本**：
  - `--identity-index` 为固定源 artifact，`--baseline-index` /
    `--candidate-index` 为既有只读副本；三者均要求 realpath 互异非嵌套、
    非 symlink、immutable entries 不共享 `(st_dev, st_ino)` 硬链接；
  - 三者 `CURRENT` 必须精确等于显式私有 `--snapshot`；固定 generation
    `manifest.json` 必须 `format=22`，公开聚合规模精确等于
    `files=103,033 / symbols=2,866,954 / refs=19,139,032`、`mounts=3`，并与
    两侧所有 fresh reader `/api/v1/stats` 实测聚合及 #169 规则一致；
  - 启动 reader 前和测量后均重算 source 与两副本 immutable content
    fingerprint（`CURRENT` + 全部 generation 文件 SHA-256，含 manifest、
    SQLite、content pack 等；仅排除 transient `index.sqlite-shm`），要求副本
    与 source 精确一致、且 source/副本前后不变；不重建 index、不做 capture。
- **既有 #164 冻结私有 workload**：
  - `--config` 复用既有 `openxref-musl-mixed-private-workload-v1` 冻结配置，
    `pin` 必须等于 `--snapshot`，`wrong_pin` 非空且不等于 pin；
  - 固定数值精确检查：`repeats=3`、`warmup_passes=1`、
    `light_concurrency=4`、`heavy_concurrency=4`、
    `light_rounds_per_block=4`、`heavy_max_requests_per_worker=8`、
    `phase_timeout_s=30`、`http_timeout_s=30`；
  - 12 条 light 查询的 opcode 计数精确为
    `6 file_window + 2 search_unique + 1 search_no_hit + 2 file_symbols +
    1 refs_page`，heavy 为 1 条 `heavy_search`（`/api/v1/search`，固定
    partial oracle）；公开 workload 仅记录计数/opcode/mount aliases/匿名
    workload id 等允许字段，真实 query/pin/oracle 始终留在私有配置中。

## 调度、fresh reader、warmup 与事件口径

每个 measured repeat 顺序严格固定为 **AB / BA / AB** 交错（repeat 0
baseline→candidate，repeat 1 candidate→baseline，repeat 2
baseline→candidate）；**每次 side × repeat 都启动一个独立 fresh
`xref serve` 进程**（独立只读副本、独立端口、独立私有日志），读完即停，
不复用 reader。每个 fresh reader 在 measured 前执行显式 warmup 并丢弃：
1 pass = 1 轮固定 light 查询（12 条）+ 1 次 bounded heavy partial 请求，
共 13 条 discarded 请求；warmup 不计入任何 summary/comparison/事件。

每个 fresh reader 测量阶段：

1. `light_alone`：4 个 light worker 并发消费固定序列；每 repeat 为
   4 rounds × 12 light queries = 48 请求，3 repeats 合计每侧 144 请求；
2. `mixed`：4 个 light worker + 4 个 heavy worker 同时过 barrier；
   light 每 repeat 固定 4 rounds × 12 = 48 请求（3 repeats 每侧合计 144）；
   heavy worker 在 light block 完成时停止，每个 worker
   每次最多 8 个请求（每 repeat 上限 4×8=32，3 repeats 每侧上限 96），inline
   heavy search 期望 bounded partial（非截断成功）；无重试/无 ramp/无额外
   工作；阶段共享绝对 deadline 与 transport timeout；
3. 同一 reader 在 warmup 后启动 `ResourceSampler`，覆盖 measured
   `light_alone + mixed` 两个 block，记录 reader 进程 CPU ticks delta、RSS
   peak/end、可用内存/磁盘最小观测；每侧 3 个 fresh reader 聚合成匿名公开
   `resources`（`reader_instances`、`sampled_instances`、`cpu_ticks_delta_total`、
   `rss_peak_kb_max`、`rss_end_kb_max`、`mem_available_min_kb`、
   `disk_free_min_bytes`）；
4. 每个 reader 额外做真实 wrong-pin control：用同一 query 带 `wrong_pin`
   发请求，要求 typed `409 snapshot_mismatch`、`error_class=http_error`、
   `partial=null`、不得 fallback 成功；任一 reader 失败即 typed
   `wrong_pin_control_failed`。

每个 measured 请求逐条匿名记录（不含真实 query/path/source/payload/日志）：

- `request_id`（`{side}-r{repeat}-{phase}-{sequence:05d}`，全局唯一）、`side`、
  `repeat`、`reader_id`、`phase`、`workload_class`（light/heavy）、`opcode`、
  `sequence`；
- `start_ms` / `end_ms` / `duration_ms`（相对所在 block 起点毫秒，精度 3 位）、
  `phase_deadline_ms`（固定 30000）、`deadline_exceeded`（timeout 或超过
  phase deadline）、`rejected`（busy/error）；
- `http_status`、`body_bytes`、`error_class`、`response_partial`、`outcome`
  （success/partial/busy/error，严格按 #164 分类，partial/busy/error 绝不
  计作 success）、`oracle_ok`、`parity_ok`；
- heavy 额外：`result_count`、`candidate_files`、`scanned_files`、`full_scan`、
  `work_fields_present`；light 的这些 heavy 工作字段必须为 null/false。

### 严格 interval 交叠

`overlap` 对每侧每 repeat 由 `mixed_light` 与 `mixed_heavy` 原始
`start_ms/end_ms` 直接重算：只有正长度 pairwise 区间交集
（`max(s_h, s_l) < min(e_h, e_l)`）才算交叠，**不是包络线重叠**；公开
`by_side_repeat` 记录 light/heavy window、heavy 数、重叠 heavy 数、重叠
pair 数、被 heavy 重叠的 light 事件数、light 窗口内 heavy 启动/完成数及
`actual_overlap`，要求两侧各 3 repeats 全部存在真实正长度交叠。

### reconciliation 与 work equivalence

- light 固定计划：`planned = 12 × 4 × 3 = 144` / phase / side，逐 opcode
  计划计数按下发顺序重算；要求 `actual == planned`、`missing=0`、
  `duplicate=0`、逐 opcode 一致；
- heavy bounded 模式：记录 `max_requests=4×8×3=96`、实际数、`missing=0`
  （无固定请求缺失；由 light 完成触发 bounded stop）、`duplicate=0`、
  per-worker 与 per-repeat 实际数、`work_fields_all_present`；
- `deadline_or_rejected` 分别统计 busy / error / timeout / **deadline_exceeded**
  数（有效报告须全为 0，因为 oracle 要求 light success/partial 且 heavy
  partial）；`deadline_exceeded` 与 transport `timeout` 分开计数：任何
  `deadline_exceeded=true` 或 `end_ms > phase_timeout_s × 1000` 的成功事件都会
  使 `all_events_within_phase_deadline=false`、reconciliation/`controls_ok`
  失败并令 `measurement_valid=false`（`all_events_bounded` 的 30.5s cleanup
  grace 只用于保留有界失败证据，不是有效测量窗口；verifier 同步重算拒绝该
  情况）；
- `work_equivalence`：light 请求序列/计数/opcode 必须完全一致；heavy 每个
  repeat 必须有请求，且每个请求的
  `(candidate_files, scanned_files, full_scan, result_count)` 工作签名集合
  两侧完全一致（同一冻结 heavy query），`comparison_allowed` 不要求计时
  相关的 heavy 请求总数恰好相等，但公开报告同时记录两侧实际 heavy 请求数；
- `parity_ok`：light 按 `(repeat, phase, sequence)` 一对一比较两侧响应
  canonical digest；heavy 按 `repeat` 比较两侧响应 canonical digest 集合；
  仅当自身 `oracle_ok=true` 且 exact digest 匹配对方同槽响应时为 true。

## 统计、比较与 verdict

从原始 public events 严格重算，verifier 不接受手工填写的派生值：

- 每侧每 phase（`light_alone` / `mixed_light` / `mixed_heavy`）及按 opcode
  的请求数、outcomes、error_classes、body_bytes 总量、oracle 计数、
  latency min/p50/p95/p99/max（#164 nearest-rank 口径）；
- `comparison.light_alone` / `comparison.mixed_light` / `comparison.heavy`：
  两侧 requests/min/p50/p95/p99/max 及 candidate−baseline delta、
  candidate/baseline ratio（p50/p95/max）；**heavy throughput 按每个 repeat
  独立相对零点分窗口**：每次 fresh reader 的 `_run_mixed_block` 重新起算
  `block_start`，不能把三轮相对时间放进同一个全局 min/max。每 repeat 用该轮
  `mixed_light + mixed_heavy` 的最小 `start_ms` 到最大 `end_ms` 得到
  `window_start_ms/window_end_ms/window_ms`、该轮 light/heavy 请求数与
  `throughput_rps = heavy_requests / window_ms × 1000`，公开在
  `comparison.heavy.per_repeat`（每项含 repeat 及 baseline/candidate 窗口）；
  聚合并发 throughput 使用 `sum(heavy_requests) / sum(window_ms) × 1000`
  （`baseline_measured_ms`/`candidate_measured_ms` 为三轮窗口之和），
  `throughput_scope` 明确标注为**包含 light 的整段 bounded mixed 窗口吞吐**
  （`sum_heavy_requests_over_sum_per_repeat_mixed_light_plus_heavy_window_ms_including_light`），
  不是持续饱和 heavy 容量；verifier 从 raw events 逐轮重算并拒绝旧全局
  min/max 公式；
- `comparison.solo_mixed_ratio`：每侧 `mixed_light / light_alone` 的
  p50/p95/max 比值及 candidate−baseline 比值差（越低表示混合负载下轻读
  隔离越好）；
- `comparison.light_isolation`：避免只用 pooled p95 掩盖各 endpoint：
  `by_side` 记录每侧每个 light opcode 的 solo/mixed `requests` 与
  nearest-rank `p95_ms`、`delta_p95_ms`、`ratio_p95`；
  `by_side_repeat` 记录每 side×repeat×light opcode 的同样 n/p95/差/比
  （30 行，全部由原始 events 重算）；
- `comparison.paired`：按同一 `(repeat, phase, sequence)` 配对两侧事件
  （heavy 只对有共同 sequence 的请求配对），给出 pairs、median/min/max
  delta（candidate−baseline）与正/负/零对数；
- `verdict`：记录 `measurement_valid`、`oracle_all_ok`、`parity_ok`、
  `controls_ok`、`reconciliation_ok`、`work_equivalence_ok`、
  `actual_overlap_all_mixed_repeats`、轻读/混合轻读/重读 p50、mixed p95、
  heavy throughput、mixed/solo p50/p95 比是否改善，`single_read_gain_extrapolated`
  恒为 false，结论只取固定闭集：
  `measurement_invalid` / `mixed_light_and_heavy_improved` /
  `mixed_light_only_improved` / `heavy_only_improved` /
  `no_mixed_improvement_measured`。`status=passed` 仅表示测量有效且全部
  控制/复核通过，**不表示 candidate 必须更快**。

## 公开报告 allowlist、脱敏与限制

公开报告 schema `openxref-android17-line-table-mixed-ab-v1`，顶层与所有嵌套
对象均为严格固定 key 闭集；禁止真实/私有路径、source/repo、query/params、
pin、配置/oracle、响应/payload、日志、URL/IP/host/private 等字段与值。
公开内容仅限：匿名 side/repeat/reader slot、请求计数/opcode/outcome、
匿名 timing/body_bytes、匿名 CPU/RSS/磁盘/内存计数、公开代码 commit、公开
binary/tool SHA-256、identity/parity/oracle/control 布尔、公开 workload
计数与固定 limitations。写入前对 `config` 非公开字符串、真实 pin、所有
私有路径/配置/provenance 路径做 redaction self-check，任一命中即 typed
`redaction_self_check_failed`；output guard 拒绝已存在/符号链接/受保护树内
输出，public 文件 0644，private evidence 0600。

限制（非 SLO/非全量 Android 指标）：

- 仅单一固定既有三仓 musl snapshot（授权模式）或小型公开 synthetic Git
  fixture（synthetic 模式）；不代表完整 Android17/Soong、部署或通用 SLO；
- 测量为同机 local loopback warm 诊断观测，依赖机器负载/内核/存储状态；
  不将 #177 单读收益外推到混合负载或轻读隔离收益；
- heavy 为固定 bounded partial search；其请求数随 light 完成时间 bounded
  stop，报告显式给出实际请求数与每请求工作签名，不把 partial 当 success；
- 公开报告无原始 payload/日志/真实 pin/查询/路径；私有 evidence（可选
  `--private-out`）只在授权环境保留，不入 Git；不修改旧归档报告字节。

## 模式与命令

### 1) 公开 synthetic Git fixture 对拍（可本地/CI）

```bash
python tools/bench-android17-line-table-mixed-ab.py \
  --fixture synthetic --binary target/release/xref \
  --out /tmp/...-public.json --private-out /tmp/...-private.json
python tools/bench-android17-line-table-mixed-ab.py --verify-report /tmp/...-public.json
```

Synthetic 模式在临时目录创建真实两代 Git fixture（小仓库 4 文件 generation
A，改动+新文件 generation B），用 clean format22 xref 建 A/B 两代独立索引，
复制两套独立只读 reader 副本，构建完整 11-query light + 1 heavy 冻结负载
（opcode 计数 `4 file_window + 2 search_unique + 1 search_no_hit +
2 file_symbols + 2 refs_page`），运行相同 AB/BA/AB、fresh reader/warmup、
wrong-pin 与跨代隔离控制（B 代 server 用 pin-A 查询必须 409
snapshot_mismatch，A/B 响应不同），验证前后 artifact 指纹不变，并输出
严格 allowlist 的 `fixture_kind=public_synthetic_git_ab` 公开报告。

### 2) 授权既有 artifact 真实 A/B（授权环境树外执行）

```bash
python3 tools/bench-android17-line-table-mixed-ab.py \
  --fixture authorized \
  --baseline-binary <CLEAN_BASELINE_STATIC_MUSL_XREF> \
  --candidate-binary <CLEAN_CANDIDATE_STATIC_MUSL_XREF> \
  --baseline-provenance <PRIVATE_BASELINE_PROVENANCE_JSON> \
  --candidate-provenance <PRIVATE_CANDIDATE_PROVENANCE_JSON> \
  --baseline-index <EXISTING_READONLY_COPY_BASELINE> \
  --candidate-index <EXISTING_READONLY_COPY_CANDIDATE> \
  --identity-index <EXISTING_IMMUTABLE_SOURCE_ARTIFACT> \
  --root <AUTHORIZED_SOURCE_ROOT> \
  --snapshot <PRIVATE_FIXED_PIN> \
  --config <PRIVATE_FROZEN_164_WORKLOAD_JSON> \
  --work-dir <NEW_PRIVATE_0700_WORK_DIR> \
  --out <NEW_TREE_EXTERNAL_PUBLIC_REPORT_JSON> \
  --private-out <NEW_TREE_EXTERNAL_PRIVATE_EVIDENCE_JSON>
```

可选 `--expect-baseline-sha256` / `--expect-candidate-sha256` 显式绑定二进制；
授权模式仍强制两侧精确固定 SHA-256/commit/version/static-musl/provenance，
不匹配即 typed 退出码 2。实际运行使用既有只读副本、identity artifact、root、
冻结 #164 配置与固定 binaries，不重建/不改动任何 artifact。

### 3) 离线独立 verifier

```bash
python tools/bench-android17-line-table-mixed-ab.py --verify-report <PUBLIC_REPORT_JSON>
```

Verifier 从 public raw events 独立重算：所有 per-event 合法性/终态分类/
deadline/reject/工作字段、phase/opcode summary latency、overlap pairwise
区间、reconciliation 计划/实际/缺失/重复、work equivalence、comparison/
ratio/paired delta/throughput、controls、verdict/status；同时强制严格
allowlist/forbidden key、identity/pin（授权模式固定 commit/SHA/version）、
redaction 自检标记、schedule/fresh reader/warmup 契约与 tool_sha256 绑定（默认
等于当前脚本摘要，历史归档可显式传 `--expect-tool-sha256`）。任何不一致、
缺失 ID、假交叠、标签交换、partial 误计、allowlist 泄漏均以 typed 非零
退出拒绝。

## 授权环境实跑结果（公开脱敏）

- 归档：`docs/data/android17-line-table-mixed-ab-254.results.json`，
  **740,966 bytes**，文件 SHA-256
  `f62d445ad1d987f9637ff6a289a86cdf808254e47ed8691ffbd6c384c4bb4892`，
  内含 `tool_sha256 =
  02346ba4287eebc0a033a6382f0b1f484d2670da330e9b25fd4465e689681ecd`
  （当前脚本精确字节绑定）。本次 review 修订**未重新运行私有负载、未改变
  语料/生产代码/索引**，768 条原始事件的值与 canonical digest 保持不变
  （`2b948fc32eee0520b6db00b59e7067ec3043728a493fe79564cf9aab0fb04a87`），
  仅重算派生值（per-repeat 吞吐、deadline 控制/计数、per-opcode 隔离）并
  更新 report/tool 绑定；旧 #164/#169/#171/#177 归档报告 bytes 不变。
- 固定 artifact 与运行口径：同一既有 #146/#164 immutable format22 三仓
  artifact（`103,033 files / 2,866,954 symbols / 19,139,032 refs / 3 mounts`），
  未 capture/未重建/未改 schema/未改生产代码；source 与两既有只读副本
  immutable 内容指纹及全树指纹前后一致、realpath 独立且无共享硬链接；
  两侧固定 binaries（上述精确 commit/SHA-256/provenance）、同一冻结 #164
  workload、AB/BA/AB 交错、6 个独立 fresh reader（每个 warmup discarded
  13 条 = 12 light + 1 heavy）、真实正长度 interval 交叠、768 个匿名事件、
  strict reconciliation 与 verifier 独立重算全部通过。
- 关键公开结果（baseline → candidate，均来自归档原始事件重算）：

| 指标 | baseline | candidate | delta / ratio |
| --- | ---: | ---: | ---: |
| light solo p50 / p95 / max (ms) | 0.947 / 296.909 / 311.243 | 0.860 / 107.393 / 110.628 | p50 ratio 0.908131；p95 ratio 0.361703 |
| mixed light p50 / p95 / max (ms) | 1.173 / 295.484 / 308.835 | 1.036 / 108.623 / 112.989 | p50 delta −0.137；p95 delta −186.861 |
| heavy p50 / p95 (ms) | 6.806 / 11.605 | 5.037 / 9.258 | p50 delta −1.769；p95 delta −2.347 |
| heavy 三轮窗口合计 measured_ms | 2655.195 | 1007.371 | 各 repeat 相对零点独立求和 |
| heavy throughput (req/s，含 light 的 bounded mixed 窗口) | 36.156 | 95.298 | throughput ratio 2.635745 |
| mixed/solo ratio p50（pooled） | 1.238648 | 1.204651 | ratio delta −0.034（p50 改善） |
| mixed/solo ratio p95（pooled） | 0.995201 | 1.011453 | ratio delta +0.016（p95 未改善） |
| paired delta median (ms) solo / mixed light / heavy | — | — | −0.113 / −0.193 / −1.587 |
| CPU ticks delta total（3 readers） | 2110 | 812 | 诊断计数 |
| RSS peak max (KB) | 511388 | 510472 | 诊断计数 |

- 每 repeat mixed 窗口（light+heavy，含 48 light + 32 heavy 请求）与吞吐：

| repeat | baseline window ms / heavy req/s | candidate window ms / heavy req/s |
| --- | ---: | ---: |
| 0 | 887.039 / 36.075 | 333.770 / 95.874 |
| 1 | 886.616 / 36.092 | 337.352 / 94.856 |
| 2 | 881.540 / 36.300 | 336.249 / 95.168 |

- 每 light opcode 的 solo/mixed p95 隔离（`comparison.light_isolation`，basis
  为 nearest-rank；每 side×repeat×opcode 的 30 行明细在归档报告的
  `by_side_repeat`）：

| opcode | baseline n(solo/mixed) | baseline p95 solo→mixed (ms) / delta / ratio | candidate p95 solo→mixed (ms) / delta / ratio |
| --- | --- | --- | --- |
| file_window | 72/72 | 1.522→1.819 / +0.297 / 1.195 | 1.399→1.928 / +0.529 / 1.378 |
| refs_page | 12/12 | 1.486→1.928 / +0.442 / 1.297 | 1.268→2.855 / +1.587 / 2.252 |
| file_symbols | 24/24 | 1.151→2.526 / +1.375 / 2.195 | 1.120→1.704 / +0.584 / 1.521 |
| search_unique | 24/24 | 306.715→307.442 / +0.727 / 1.002 | 108.989→112.701 / +3.712 / 1.034 |
| search_no_hit | 12/12 | 284.104→289.402 / +5.298 / 1.019 | 104.217→107.528 / +3.311 / 1.032 |

- 完备性与控制：两侧 light_alone / mixed_light 各 `144/144 success`
  （0 partial/busy/error/timeout），mixed_heavy 各 `96/96 partial`
  （0 success/busy/error，work 签名两侧一致：
  `candidate_files=42096, scanned_files=2, full_scan=false, result_count=20`），
  `96` heavy 请求两侧相等；overlap 6/6 side×repeat 真实交叠（192 个 heavy
  与 light 重叠、1125 个正长度区间 pair），oracle/parity/work-equivalence/
  reconciliation/所有 controls 及 `actual_overlap_all_mixed_repeats` 全为
  true，verdict `conclusion=mixed_light_and_heavy_improved`、
  `single_read_gain_extrapolated=false`，`--verify-report` 独立复算通过。
- 解读限制：上述为同机 local loopback warm 诊断观测，仅代表该固定三仓
  snapshot 与冻结 12 light + 1 heavy 负载，不代表完整 Android17/Soong/
  部署或通用 SLO；heavy 为固定 bounded partial 查询；192/192 heavy 都真实与
  light 交叠，但每轮仅 **19/48 light 事件**与 heavy 重叠，且 heavy 在 cap
  （每轮 32）后仍有 light 继续执行（heavy 窗口约 50–69 ms，而 mixed light
  窗口 334–887 ms），因此这是非持续饱和压力；**绝对混合性能明显改善，但轻读
  隔离并非全面改善**：pooled p50 ratio 略改善，pooled p95 ratio 变差，
  per-opcode 中 file_symbols 的 mixed/solo p95 ratio 改善（2.195→1.521），
  file_window/refs_page/search_unique/search_no_hit 的 ratio 变差或基本持平
  （小样本波动，尤其 refs_page n=12），不能把 pooled 指标当作所有 endpoint
  的隔离结论。报告不把 #177 单读收益当混合收益，也**不强制正收益**；公开
  报告仅含匿名计数/timing/布尔/公开 SHA/identity，不含真实 pin/query/
  路径/source/响应/日志，私有 evidence 仅留授权环境不入 Git。
