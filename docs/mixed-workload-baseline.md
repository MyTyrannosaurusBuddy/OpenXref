# 本地混合负载测量基线（#36 第一阶段）

Harness：`tools/mixed-workload.py`；回归测试：`tools/test_mixed_workload.py`；
当前归档：`docs/data/mixed-workload-5c5e5b0.manifest.json` 和
`docs/data/mixed-workload-5c5e5b0.results.json`（此前
`mixed-workload-033084d.*` 保留为记账修复前历史基线）。本轮只建立本地隔离
实例的测量基线：不改 worker/admission 默认值、不加取消机制、不测试线上、
不重做已验收的 refs/include/span 预算。

## 固定环境与身份

- 环境：Linux WSL2 `6.18.58.1-microsoft-standard-WSL2-x86_64`，Python 3.12.3，
  16 CPU；`xref serve` 仅绑定 `127.0.0.1` 随机端口，使用现有默认
  worker/admission：`/api/v1/health` 报告 `workers=16`、
  `queue_timeout_ms=10000`（未设置 `OPENXREF_QUEUE_TIMEOUT_MS`，未改默认值）。
- binary：commit `5c5e5b085e4b8ab03a75c86ed5bf8d4b43c1928c`
  （`dirty=false`，version 0.1.0，format 21），SHA-256
  `34d3581b13229ea3c337b4f44240374558a5e1e423dc58bf990b6739a5f69fc3`。
- 隔离实例：harness 在临时目录生成固定语料、`xref index` 建库、启动本地
  `xref serve --bind 127.0.0.1` 随机端口，结束后终止 server 并清理临时目录；
  每个阶段都带真实 HTTP 请求，不访问线上部署或外部网络。
- 固定语料：generator v1，seed `20261216`，320 个 `src/file_XXXX.c`，每文件
  60 行，共 1,264,293 bytes；语料 digest sha256
  `bdadccd764f78d007e1181ec224b6dd60f1acfc63a20e401a96ed34d05c993d1`。
  索引 identity：generation/snapshot `gen-1797419457228`，320/320 parsed，
  symbols 37,760，refs 19,200（全部 resolved，仅诊断，不作准确率），
  facts 0 hit / 320 miss。

## 工作负载与测量口径

- 轻量请求：轮换 120 个 `/api/v1/file`（`start_line=0&end_line=40`）和 120 个
  `/api/v1/xref`（固定定义点 `src/file_XXXX.c` 0-based line 1 character 4，
  期望 resolved）共 240 请求/阶段，`light_concurrency=4`。
- 重负载：24 个并发客户端持续发送 `/api/v1/search?q=/worker_[0-9]+_[0-9]+/&limit=50`
  （正常较重全文搜索），直到本轮混合阶段的轻量请求结束；`heavy_concurrency=24`。
- 阶段：
  1. `light_alone`：仅轻量 file/xref 请求；
  2. `mixed`：同一组轻量请求与 24 并发重搜索同时运行（health 每 20ms 独立采样）；
  3. `recovery`：所有重请求线程退出后立即重跑同一组轻量请求，并检查
     `/api/v1/health` 的 `active_jobs` 是否回到 0、`available_workers` 是否恢复。
- 延迟口径：Python `time.perf_counter()` 包裹单次 HTTP 请求（含读取/JSON
  解析），p50/p95/p99 用 nearest-rank (`sorted[ceil(p*n)-1]`)。绝对时延是
  该环境下的基线，不是 CI 红线。
- 结果分类：`success`、`busy`（HTTP 503 / `code=busy`）、`partial`（HTTP 200 且
  `complete=false` 或 `truncated=true` 等）、`error`（传输/非法 JSON/其他状态）。
  `busy` 和 `partial` 单独计数，不混入成功；任何 `error`、worker 异常或计划/
  记账请求数不一致都会使 harness 非零退出并写 `status=failed`。
- **记账核对**：每个轻量阶段记录 `planned_requests`、`accounted_requests`、
  `missing_requests`、`extra_requests`、按端点计划/记账/缺失数、
  `worker_errors`；HTTPError body 读中断（如 `IncompleteRead`）、客户端超时
  和 handler/worker 异常都转成显式 `error` 记录或 worker 错误，不能被丢出
  统计；`/api/v1` 的每个计划请求都必须有对应记录，缺失必须失败。
- **重叠证据**：重请求记录带完成时间，按轻量窗口分为
  `heavy_completed_before_light`、`heavy_completed_during_light`、
  `heavy_completed_after_light`；不再提供把预热/收尾混进同一窗口的
  `approx_requests_per_s` rate。

## 实际结果

| 阶段/工作负载 | 计划/记账 | success | busy | partial | error | p50 ms | p95 ms | p99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| light_alone（轻量） | 240/240 | 240 | 0 | 0 | 0 | 1.194 | 2.448 | 3.758 |
| mixed 轻量（file/xref） | 240/240 | 240 | 0 | 0 | 0 | 11.105 | 19.266 | 22.824 |
| mixed 重搜索（limit=50） | 动态 720 | 0 | 0 | 720 | 0 | 23.740 | 34.154 | 41.344 |
| recovery 轻量 | 240/240 | 240 | 0 | 0 | 0 | 0.985 | 1.817 | 2.228 |

补充原始观测：

- 所有轻量阶段 `missing_requests=0`、`extra_requests=0`、
  `missing_by_endpoint={file:0,xref:0}`、`worker_errors=[]`；
  `summary.accounting_ok=true`；xref 解析状态全部 `resolved`。
- mixed 轻量按端点：file 120 请求 p50/p95/p99 `10.066/17.951/20.339 ms`；
  xref 120 请求 `12.163/19.927/32.899 ms`。
- 重搜索 720 请求全部为 `partial`：查询匹配大量行且 `limit=50`，
  `complete=false/truncated=true` 是正常分页/截断，单列为 partial 不混入
  success；没有 `busy`/`error`。
- 重叠证据（mixed）：轻量窗口 `0.716 s`；重请求 720 条中窗口前完成 2 条、
  窗口内完成 **694** 条、窗口后收尾完成 24 条；三个分桶合计等于 720。
- 并发采样：mixed 阶段 32 个 health 样本，`active_jobs` 最大 16、
  `available_workers` 最小 0、`overloaded=true` 26 个样本，确认重负载占满现有
  16 worker。
- 恢复：撤去重负载后 `active_jobs` 回到 0、`available_workers=16`、
  `overloaded=false`，drain 0.291 ms；recovery 240/240 success，
  `recovered=true`，p95/p99 回到 1.817/2.228 ms。
- 全阶段 `busy=0`（混合 light busy=0）；`busy`/`partial`/`error` 分开计数。

## 复跑命令与 smoke/负例测试

```bash
# 固定默认参数本地基线（约 4 秒）
python3 tools/mixed-workload.py \
  --binary /path/to/xref \
  --out /tmp/mixed-baseline

# 小型 smoke + 记账/错误处理回归测试（不做绝对时延断言）
XREF_BIN=/path/to/xref python3 tools/test_mixed_workload.py -v
```

`tools/test_mixed_workload.py` 共 10 项：generator 确定性、nearest-rank 百分位、
响应分类、light 端点混合、缺失 binary 不误报成功、HTTPError body 读失败
显式 error、计划/worker 错误记账、worker 异常不丢请求、真实 binary 小型 smoke
（24 文件/24 轻量请求/2 重并发，核对 accounting/overlap 字段与恢复，不按绝对
时延判红）、以及真实 binary 下对 mixed 阶段一个 xref 响应注入
`HTTPError(503).read()`→`IncompleteRead` 的负例：worker 不中止、该失败计入
`error=1`、计划=记账=24、总体退出非零并写 `status=failed`；percentile 不能把
丢失请求当成功。CI package job 运行同一测试命令。

## 限制与未验证

- 仅本地 WSL2 隔离实例和小型固定生成语料；结果不外推到 AOSP/XNU、10k/100k
  或线上并发规模。
- 本轮没有修改 worker 数、admission 超时、队列策略或取消机制；仅记录现状。
- `busy` 实际为 0（16 worker + 10s queue timeout 足以吸收本轮 24 并发短搜索），
  未为了制造 busy 修改默认配置；harness 已把 busy/partial/error 分开定义。
- HTTP 客户端为 Python 线程 + 标准库 urllib；延迟包含客户端侧调度和 JSON
  解析，不是服务端纯处理时间；跨机器绝对值不可直接比较。
