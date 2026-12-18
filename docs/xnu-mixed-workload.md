# XNU 固定混合读取基准（#55）

本基准扩展现有 `tools/bench-xnu-baseline.py`（`--mixed` 模式），复用已验收的
XNU 固定 checkout（commit `f6217f8`，5,698 tracked / 5,683 indexed，digest
`2cff3857…`）和阅读 golden 任务
`throttle_lowpri_io_call_to_definition`，运行一组固定轻阅读链与一组固定重搜索，
先分别单独运行，再按固定并发混跑。不改核心索引/服务，不重跑单客户端顺序归档
（`docs/xnu-reading.*` 保持不变），也不定义 SLO。

**最值得关注的量级**（单一固定 XNU 语料、单实例、L1 heuristic，不是 SLO）：
重搜索并发混跑时，轻阅读请求 p50/p95 从单独运行的 `1.462/20.586 ms` 升到
`20.691/90.662 ms`，轻链整体 p50 从 `24.659 ms` 升到 `129.364 ms`，进程 RSS
峰值从 `45,932 KB` 升到 `76,460 KB`（约 1.66×）。吞吐数字（heavy
387.001 → 284.935 req/s）应与这个轻链退化一起阅读。代码/归档默认固定值已对齐
为 40 条轻链与 64 条 heavy-alone 请求。

## 固定负载与测量口径

- 轻阅读链（1 组）：golden 任务
  `throttle_lowpri_io_call_to_definition` 的完整 `search → file → xref → refs`
  四步，每步都按既有 golden 精确校验点（snapshot_id、hit 点位、文件窗口行文本、
  xref 目标 definition 点位、refs 证据）；`light_concurrency=1`、每阶段 **40 条链
  / 160 请求**。
- 重搜索（1 组）：固定 `q=panic`、`limit=50`、`heavy_concurrency=16`；
  `heavy_alone` 固定 **64 请求**，`mixed` 阶段 worker 循环直到轻阅读链结束。
  由于 `limit=50` 且命中 >50，响应为 `complete=false/truncated=true`，归类为
  **partial**（不是错误）；busy/error 单独计数。
- 阶段：
  1. `light_alone`：仅 40 条轻阅读链；
  2. `heavy_alone`：仅 16 并发重搜索 64 请求；
  3. `mixed`：16 个重搜索 worker 持续运行，同时顺序执行 40 条轻阅读链；轻链完成
     后 stop 重 worker（不发送取消请求）。
- 延迟：每个 HTTP 请求 Python `perf_counter()` 包裹（含 JSON 解码），nearest-rank
  p50/p95/p99；另记录轻阅读链整体延迟。每个阶段的结果都保存每个请求的
  `request_intervals`（`request_id`、`kind`、`started_s`、`completed_s`）。
- 请求级重叠（主口径）：对真实轻 HTTP 请求区间与真实重搜索请求区间做严格
  区间相交（`light.started_s < heavy.completed_s` 且
  `heavy.started_s < light.completed_s`；仅接触边界不算重叠），记录
  `heavy_overlapping_light`、`light_overlapping_heavy`、
  `overlapping_request_pairs`、`overlap_observed`；harness 要求
  `overlap_observed=true`，否则失败。
  - 另保留粗粒度 phase window 指标（`phase_heavy_overlapping_light`、
    `phase_overlap_observed`、按完成时间分桶 `before/during/after`）；phase
    window 不是单个轻请求，不能替代请求级交集。
  - 明确限制：两者都只是客户端观测的 HTTP 请求区间，**都不是服务端执行同时性
    证据**（worker 排队/调度未观测）。归档在
    `overlap_evidence.server_execution_simultaneity_measured=false` 和
    `measurement.overlap_scope_note` 中显式标注。
- 吞吐：`requests / (max(completed_s) - min(started_s))`（并记录 phase wall）；
  不把预热/收尾混成近似 rate。
- 逐请求对账：每个 HTTP 请求在发起前由阶段 `MixedRequestLedger` 独立登记
  `request_id` 与 `kind`，终态记录按同一 `request_id` 回填并校验 `kind` 一致；
  完成后按 ID 对账（而不是用终态列表长度当计划数）。每阶段记录
  `planned/accounted/missing/extra`、`missing_request_ids`、
  `extra_request_ids`、`duplicate_request_ids`、`kind_mismatch_requests`/
  `kind_mismatch_request_ids`、按端点计数、`worker_errors`、
  `validation_failures`、`error_samples`；任何丢失/多计/重复/ID kind 对调/
  worker 异常/golden 校验失败/请求级无重叠都会使 harness 非零退出。动态重搜索
  请求也在发起前登记；若终态记录丢失，`planned_requests` 仍保持登记数并报告
  missing。
- RSS：20ms 采样本地 `xref serve` 的 `/proc/<pid>/status VmRSS`，记录各阶段
  min/max/first/last/samples 及全阶段峰值；非 Linux 环境标记 `available=false`。
- 取消：服务端没有取消接口，harness 不发送取消；manifest/results 明确记录
  `cancellation: {supported:false, tested:false, note:"...not tested."}`。

## 固定身份与环境

- Binary：`~/openxref/bin/xref`，commit
  `d00944cf68c3b0f105be2aae8050d99e1ec0c9d2`，`dirty=false`，format `22`，
  extractor `43`，version `0.1.0`。
- 本次 fresh 临时索引：`gen-1797590860012`（format 22，extractor 43），
  files 5,683 / symbols 399,018 / refs 2,215,111；建索引 wall `129.557 s`，
  `RAYON_NUM_THREADS=4`；服务端 health `workers=64`、`queue_timeout_ms=10000`。
- 运行环境：计算云 `10.227.192.155`，Linux `5.4.0-148-generic` x86_64，
  AMD EPYC 7763 64-Core（cpu_count=256），RAM 约 503.7 GiB，Python 3.8.10；
  起始 load average `[15.31, 14.35, 14.74]`；OS page cache 未 drop。
- 归档：`docs/data/xnu-mixed-workload.manifest.json` 与
  `docs/data/xnu-mixed-workload.results.json`。

## 复现命令

本地脚本为 `tools/bench-xnu-baseline.py`；本次归档在云端复制为
`/tmp/bench-xnu-baseline-rework.py` 后执行（manifest `command` 记录同一命令）：

```bash
python3 /tmp/bench-xnu-baseline-rework.py \
  --mixed \
  --corpus /home/wangxiaojian3/openxref/src/xnu \
  --binary /home/wangxiaojian3/openxref/bin/xref \
  --out /home/wangxiaojian3/openxref-bench/xnu-mixed-d00944c-rework55 \
  --work-dir /home/wangxiaojian3/openxref-bench \
  --threads 4 \
  --mixed-light-chains 40 \
  --mixed-heavy-concurrency 16 \
  --mixed-heavy-alone-requests 64 \
  --mixed-heavy-query panic \
  --mixed-heavy-limit 50
```

## 实测结果（2026-12-18）

| 阶段 | 请求（审计） | success / busy / partial / error | p50 / p95 / p99 ms | 吞吐 / 链延迟 |
|---|---|---|---|---|
| `light_alone` | 160（160/160） | 160 / 0 / 0 / 0 | 1.462 / 20.586 / 20.842 | 链 p50/p95 24.659 / 25.260 ms |
| `heavy_alone` | 64（64/64） | 0 / 0 / 64 / 0 | 35.903 / 58.898 / 62.227 | 387.001 req/s（记录窗口 0.165374 s） |
| `mixed` 轻链 | 160（160/160） | 160 / 0 / 0 / 0 | 20.691 / 90.662 / 111.202 | 链 p50/p95 129.364 / 175.887 ms |
| `mixed` 重搜索 | 1542（1542/1542） | 0 / 0 / 1542 / 0 | 55.882 / 71.921 / 77.686 | 284.935 req/s（记录窗口 5.411752 s） |

关键核对数据：

- 四阶段 `request_intervals` 均逐请求记录且 `request_id` 唯一：
  160 / 64 / 160 / 1542；`accounting.reconciliation=request_id_registered_before_dispatch`，
  `planned=accounted` 分别为 160 / 64 / 160 / 1542，`missing/extra/duplicate` 均为 0，
  `worker_errors=[]`。
- 混合阶段轻链窗口 `light_window_s=5.359524`（请求级窗口相对 phase
  `0.003427..5.364343`，phase wall `5.413914 s`）；请求级真实区间相交：
  `heavy_overlapping_light=1542`、`light_overlapping_heavy=160`、
  `overlapping_request_pairs=4086`、`overlap_observed=true`。粗粒度 phase
  重叠也记录为 `phase_heavy_overlapping_light=1542`、`phase_overlap_observed=true`；
  完成时间分桶 `before=0 / during=1526 / after=16`。两者都只表示客户端观测的
  HTTP 区间，不证明服务端执行同时性。
- 所有阶段 `validation_failures=0`、`error=0`、`busy=0`，`status=success`、
  `failed_reasons=[]`。
- RSS（VmRSS）：`light_alone` max 45,932 KB；`heavy_alone` max 55,748 KB；
  `mixed` 轻链 max 76,404 KB；`mixed` 重搜索 max 76,460 KB；全阶段峰值
  **76,460 KB（约 74.7 MiB）**。
- 取消：**未测**（服务端无取消接口）；没有把 busy/partial/取消混为一类。
- 混合阶段轻链延迟升高与重搜索吞吐下降（387.001 → 284.935 req/s）只记录为
  本次实例观测，不做归因或 SLO 判定。

## 夹具单测

`tools/test_bench_xnu_baseline.py` 共 **18 项**（原 14 项更新 + 4 项新增）：
- `test_mixed_accounting_reconciles_independent_request_ids_for_missing_and_extra`：
  独立登记 2 条只给 1 条终态 → `planned=2/accounted=1/missing=1`；重复终态 →
  `extra=1 + duplicate_request_ids`；未知 ID 与缺失 ID 同时报告；
- `test_mixed_accounting_rejects_swapped_kinds_for_registered_ids`：登记
  `a→file, b→spans`、终态对调成 `a→spans, b→file` 时按 ID 校验 kind，报告
  `kind_mismatch_requests=2`/`kind_mismatch_request_ids=["a","b"]`、missing/extra
  与 gate problems，不再因计数相等假通过；
- `test_mixed_request_ledger_registers_before_terminal_records`：发起前登记
  `request_id`，终态之前 `planned` 已存在；
- `test_mixed_phase_registers_dynamic_heavy_before_dispatch_and_detects_lost_terminal`：
  动态混合重请求在发起前登记，故意丢弃一条终态记录时 `planned` 不缩水并报告
  missing；
- `test_mixed_overlap_uses_real_light_request_gaps_and_true_overlap`：gap-only
  控制（轻请求 `[0,1]`、`[3,4]`，重请求 `[1.4,2.6]`）请求级相交为 0（coarse
  phase 仍为 1，单独标注）；真 overlap、边界不重叠与完全无重叠分别断言；
- 其余更新：既有 missing/extra/worker 异常、classification/validation、golden
  pin、RSS 可用/不可用；
- `test_archived_mixed_manifest_results_and_accounting`：归档字段、逐请求区间
  唯一性与 `planned/accounted/missing/extra/duplicate`、从归档
  `request_intervals` 重算交集一致性、RSS、取消未测标记与 summary 一致性。

## 限制

- 单个固定语料（已验收 XNU checkout）、单实例、单机（计算云）；不是 AOSP、
  线上服务或多实例扩展结论，不是 SLO。
- 仅 L1 tree-sitter heuristic 索引，无 SCIP/语义 origin；resolved/partial 数
  不是准确率。
- 固定 1 条轻阅读 golden 链和 1 个重搜索 query，不是完整 benchmark 矩阵；
  未覆盖并发轻链、取消、request deadline、其他平台。
- 重叠基于客户端 `perf_counter` 观测的 HTTP 请求区间，不是服务端执行开始/结束
  或 worker 调度证据。
- 仅记录本次观测；不修改 worker/admission 默认值或核心行为，不重跑/覆盖
  单客户端顺序归档。
