# XNU 固定混合读取基准（#55）

本基准扩展现有 `tools/bench-xnu-baseline.py`（`--mixed` 模式），复用已验收的
XNU 固定 checkout（commit `f6217f8`，5,698 tracked / 5,683 indexed，digest
`2cff3857…`）和阅读 golden 任务
`throttle_lowpri_io_call_to_definition`，运行一组固定轻阅读链与一组固定重搜索，
先分别单独运行，再按固定并发混跑。不改核心索引/服务，不重跑单客户端顺序归档
（`docs/xnu-reading.*` 保持不变），也不定义 SLO。

**最值得关注的量级**（单一固定 XNU 语料、单实例、L1 heuristic，不是 SLO）：
重搜索并发混跑时，轻阅读请求 p50/p95 从单独运行的 `1.969/20.231 ms` 升到
`21.395/90.490 ms`（约 10×），轻链整体 p50 从 `24.328 ms` 升到 `126.074 ms`，
进程 RSS 峰值从 `46,288 KB` 升到 `75,472 KB`（约 1.6×）。吞吐数字（heavy
343.325 → 292.704 req/s）应与这个轻链退化一起阅读。
代码/归档默认固定值已对齐为 40 条轻链与 64 条 heavy-alone 请求。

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
  p50/p95/p99；另记录轻阅读链整体延迟。
- 确切重叠：按真实 `perf_counter` 区间计算，`heavy started_s < light_finished_s`
  且 `heavy completed_s > light_started_s` 即重叠；同时记录按完成时间分桶
  `before/during/after`，要求 `overlap_observed=true`，否则 harness 失败。
- 吞吐：`requests / (max(completed_s) - min(started_s))`（并记录 phase wall）；
  不把预热/收尾混成近似 rate。
- 逐请求对账：每阶段记录 `planned/accounted/missing/extra`、按端点计数、
  `worker_errors`、`validation_failures`、`error_samples`；任何丢失/多计/
  worker 异常/golden 校验失败/无重叠都会使 harness 非零退出。
- RSS：20ms 采样本地 `xref serve` 的 `/proc/<pid>/status VmRSS`，记录各阶段
  min/max/first/last/samples 及全阶段峰值；非 Linux 环境标记 `available=false`。
- 取消：服务端没有取消接口，harness 不发送取消；manifest/results 明确记录
  `cancellation: {supported:false, tested:false, note:"...not tested."}`。

## 固定身份与环境

- Binary：`~/openxref/bin/xref`，commit
  `d00944cf68c3b0f105be2aae8050d99e1ec0c9d2`，`dirty=false`，format `22`，
  extractor `43`，version `0.1.0`。
- 本次 fresh 临时索引：`gen-1797586809779`（format 22，extractor 43），
  files 5,683 / symbols 399,018 / refs 2,215,111；建索引 wall `130.039 s`，
  `RAYON_NUM_THREADS=4`；服务端 health `workers=64`、`queue_timeout_ms=10000`。
- 运行环境：计算云 `10.227.192.155`，Linux `5.4.0-148-generic` x86_64，
  AMD EPYC 7763 64-Core（cpu_count=256），RAM 约 503.7 GiB，Python 3.8.10；
  起始 load average `[15.89, 16.31, 17.65]`；OS page cache 未 drop。
- 归档：`docs/data/xnu-mixed-workload.manifest.json` 与
  `docs/data/xnu-mixed-workload.results.json`。

## 复现命令

```bash
python3 tools/bench-xnu-baseline.py \
  --mixed \
  --corpus ~/openxref/src/xnu \
  --binary ~/openxref/bin/xref \
  --out ~/openxref-bench/xnu-mixed-d00944c \
  --work-dir ~/openxref-bench \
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
| `light_alone` | 160（160/160） | 160 / 0 / 0 / 0 | 1.969 / 20.231 / 20.593 | 链 p50/p95 24.328 / 25.361 ms |
| `heavy_alone` | 64（64/64） | 0 / 0 / 64 / 0 | 40.525 / 65.896 / 68.363 | 343.325 req/s（记录窗口 0.186412 s） |
| `mixed` 轻链 | 160（160/160） | 160 / 0 / 0 / 0 | 21.395 / 90.490 / 103.649 | 链 p50/p95 126.074 / 157.325 ms |
| `mixed` 重搜索 | 1530（1530/1530） | 0 / 0 / 1530 / 0 | 54.245 / 66.835 / 70.942 | 292.704 req/s（记录窗口 5.227115 s） |

关键核对数据：

- 轻链独占阶段 `light_window_s=0.983415`，重搜索 64 个请求全部 200 且为预期
  partial（limit=50 截断），无 busy/error；每请求均入账。
- 混合阶段轻链窗口 `light_window_s=5.187601`（phase wall 5.229379 s）；
  重搜索完成 1530 条：完成后分桶 `before=0`、`during=1514`、`after=16`，
  区间相交 `heavy_overlapping_light=1530`，`overlap_observed=true`；
  重搜索 1530/1530 入账，轻链 160/160 入账，均无 missing/extra/worker error。
- 所有阶段 `validation_failures=0`、`accounting` 完全对平、`worker_errors=[]`；
  `status=success`、`failed_reasons=[]`。
- RSS（VmRSS）：`light_alone` max 46,288 KB；`heavy_alone` max 58,840 KB；
  `mixed` 轻链 max 75,332 KB；`mixed` 重搜索 max 75,472 KB；全阶段峰值
  **75,472 KB（约 73.7 MiB）**。
- 取消：**未测**（服务端无取消接口）；没有把 busy/partial/取消混为一类。
- 混合阶段轻链延迟升高与重搜索吞吐下降（343.325 → 292.704 req/s）只记录为
  本次实例观测，不做归因或 SLO 判定。

## 夹具单测

`tools/test_bench_xnu_baseline.py` 由 8 项增至 13 项，并增加 archived mixed
结果校验（共 14 项）：
- `test_mixed_accounting_detects_missing_extra_and_worker_errors`：识别缺请求、
  多计请求与 worker 异常；
- `test_mixed_overlap_classifies_exact_intersections_and_no_overlap`：识别精确
  区间相交、边界不重叠与完全无重叠（`overlap_observed=false`）；
- `test_mixed_classification_summary_and_validation_errors`：busy/partial/error
  分类、p50/p95、validation failure 记录；
- `test_mixed_light_specs_use_golden_task_and_pin`：golden 任务与 pin/refs handle；
- `test_process_rss_sampler_handles_available_and_unavailable`：RSS 采样可用/不可用；
- `test_archived_mixed_manifest_results_and_accounting`：归档混合结果字段、
  逐请求对账、重叠合计、RSS、取消未测标记与 summary 一致性。

## 限制

- 单个固定语料（已验收 XNU checkout）、单实例、单机（计算云）；不是 AOSP、
  线上服务或多实例扩展结论，不是 SLO。
- 仅 L1 tree-sitter heuristic 索引，无 SCIP/语义 origin；resolved/partial 数
  不是准确率。
- 固定 1 条轻阅读 golden 链和 1 个重搜索 query，不是完整 benchmark 矩阵；
  未覆盖并发轻链、取消、request deadline、其他平台。
- 仅记录本次观测；不修改 worker/admission 默认值或核心行为，不重跑/覆盖
  单客户端顺序归档。
