# 本地混合负载测量基线（#36 第一阶段）

Harness：`tools/mixed-workload.py`；回归测试：`tools/test_mixed_workload.py`；
归档：`docs/data/mixed-workload-033084d.manifest.json` 和
`docs/data/mixed-workload-033084d.results.json`。本轮只建立本地隔离实例的
测量基线：不改 worker/admission 默认值、不加取消机制、不测试线上、不重做
已验收的 refs/include/span 预算。

## 固定环境与身份

- 环境：Linux WSL2 `6.18.58.1-microsoft-standard-WSL2-x86_64`，Python 3.12.3，
  CPU 16（`/api/v1/health` 报告 `workers=16`、`queue_timeout_ms=10000`，即现有
  默认 admission 设置；未设置 `OPENXREF_QUEUE_TIMEOUT_MS`）。
- binary：commit `033084d65dd536282b446e1ffd3240298f5ada1f`
  （`dirty=false`，version 0.1.0，format 21），SHA-256
  `d71db4f371076e6d4784526418358e1c0fad8bee2d9eeff7d29a37e3639485f6`。
- 隔离实例：harness 在临时目录生成固定语料、`xref index` 建库、启动本地
  `xref serve --bind 127.0.0.1` 随机端口，结束后终止 server 并清理临时目录；
  每个阶段都带真实 HTTP 请求，不访问线上部署或外部网络。
- 固定语料：`tools/mixed-workload.py` generator v1，seed `20261216`，320 个
  `src/file_XXXX.c`，每文件 60 行，共 1,264,293 bytes；语料 digest sha256
  `bdadccd764f78d007e1181ec224b6dd60f1acfc63a20e401a96ed34d05c993d1`。
  索引 identity：generation/snapshot `gen-1797418198581`，320/320 parsed，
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
  `busy` 和 `partial` 单独计数，不混入成功；任何 `error` 或恢复失败都会使
  harness 非零退出并写 `status=failed`。

## 实际结果

| 阶段/工作负载 | 请求数 | success | busy | partial | error | p50 ms | p95 ms | p99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| light_alone（轻量） | 240 | 240 | 0 | 0 | 0 | 1.221 | 2.761 | 3.816 |
| mixed 轻量（file/xref） | 240 | 240 | 0 | 0 | 0 | 11.118 | 20.944 | 30.104 |
| mixed 重搜索（limit=50） | 724 | 0 | 0 | 724 | 0 | 24.014 | 38.807 | 52.349 |
| recovery 轻量 | 240 | 240 | 0 | 0 | 0 | 1.131 | 2.259 | 2.553 |

补充原始观测：

- mixed 轻量按端点：`file` 120 请求 p50 10.329/p95 19.016/p99 24.558 ms；
  `xref` 120 请求 p50 11.836/p95 20.944/p99 33.338 ms；xref 解析状态全部
  `resolved`。
- 重搜索 724 请求 / 0.73 s（约 992 req/s），响应全部为 `partial`：查询匹配
  大量行且 `limit=50`，响应 `complete=false/truncated=true` 是预期分页/截断
  语义，不是错误；本轮分开计数，未把 partial 计作 success。
- 并发/占用采样：mixed 阶段 29 个 health 样本，`active_jobs` 最大 16、
  `available_workers` 最小 0、`overloaded=true` 样本 20 个，说明 24 个重搜索
  客户端确实占满/超过现有 16 worker 并占用了 admission 队列。
- 恢复：撤去重负载后 `active_jobs` 回到 0、`available_workers=16`、
  `overloaded=false`，drain 用时 0.329 ms；light recovery 240/240 success，
  p95/p99 回到 2.259/2.553 ms（与 light_alone 接近），`recovered=true`。

## 复跑命令与 harness smoke

```bash
# 固定默认参数本地基线（约 4 秒）
python3 tools/mixed-workload.py \
  --binary /path/to/xref \
  --out /tmp/mixed-baseline

# 小型 smoke + 判定/错误处理回归测试（不做绝对时延断言）
XREF_BIN=/path/to/xref python3 tools/test_mixed_workload.py -v
```

`tools/test_mixed_workload.py` 共 6 项：generator 确定性、nearest-rank 百分位、
响应分类（success/busy/partial/error）、轻量端点混合、缺失 binary 不误报成功、
真实 binary 的小型 smoke（24 文件/24 轻量请求/2 重并发，验证计数、读数均存在、
恢复成功、recorded workers/queue_timeout/snapshot/build；不以延迟阈值判红）。
CI package job 运行同一测试命令。

## 限制与未验证

- 仅本地 WSL2 隔离实例和小型固定生成语料；结果不外推到 AOSP/XNU、10k/100k
  或线上并发规模。
- 本轮没有修改 worker 数、admission 超时、队列策略或取消机制；仅记录现状。
- `busy` 实际为 0（16 worker + 10s queue timeout 足以吸收本轮 24 并发短搜索），
  但 harness 已把 busy/partial/error 分开定义并能识别非成功响应；没有为了
  制造 busy 修改默认配置或人工注入线上负载。
- HTTP 客户端为 Python 线程 + 标准库 urllib；延迟包含客户端侧调度和 JSON
  解析，不是服务端纯处理时间；跨机器绝对值不可直接比较。
