# Android17 固定自定义 musl 快照混合读负载基准（#164）

本基准在既有已授权 #146 固定三仓 musl 快照上只读测量轻读查询在单读与
有界重读并发下的表现；不重新 capture/index，不修改生产代码、索引格式、
worker/admission 默认值或资源限制，也不做部署或正式 SLO 验收。

## 范围与只读 artifact 边界

- 复用 #146 已验收的既有 immutable musl artifact（公开聚合规模
  `103,033` indexed files、`19,139,032` refs、三选中 mount 匿名别名
  `repo-a`/`repo-b`/`repo-c`），不新建索引、不重新抓取、不 dirty capture、
  不访问其他私有仓库或全树/Soong。
- 实际运行使用既有 clean static-musl release binary：
  code commit `2c658d05d2aef609acf6c93ad8f0c3abb22d72b3`、version `0.1.0`、
  index format `22`、`dirty=false`，binary SHA-256
  `4ed2ba82fab62abbfe10022d1e705a542800af1ed73f4bd81fb4352e4bd63239`
  （与 #146 公开 provenance 相同；`--expect-code-commit` /
  `--expect-binary-sha256` 实测匹配）。
- 为满足“原 artifact/`CURRENT`/快照目录不变”，独立 loopback `xref serve`
  reader 从既有 immutable artifact 的**临时只读副本**读取（未重新索引或
  capture；该次 reader 不写原目录运行期文件）；公开报告如实记录
  `artifact.reader_used_temporary_copy=true`。原 artifact 的 immutable 内容
  （`CURRENT`、generation `manifest.json`、`index.sqlite`/WAL/内容 pack/
  segments 的 size/mtime/inode 与大数据头尾哈希）在运行前后比对为
  `artifact_identity_unchanged=true`；`.reader-leases` 与 SQLite
  `index.sqlite-shm` 是库读进程运行期 transient registry/shared-memory，明确
  不计入 immutable identity 检查；未触碰既有服务/端口/配置/sysctl。
- 不修改生产代码、索引格式、worker 数、admission 或资源限制；无新功能部署。

## 冻结 workload 与私有真值

私有 workload 配置在授权环境本地定义并在测量前冻结，公共报告只暴露匿名
opcode/query class、聚合计数/字节/时延/资源与 opaque aliases，不含真实路径、
revision、源码、query/token 文本、pin、URL/IP、配置或原始错误：

- 12 个 light 读查询：`6 file_window`（三 mount 各 2 个已知 committed
  window）、`2 search_unique`（固定快照唯一文本精确命中）、`2 file_symbols`、
  `1 refs_page`（既有固定快照符号首屏精确引用）、`1 search_no_hit`。
  - `file_window`/`search_unique`/`search_no_hit` 真值来自固定提交的 raw
    `git show` blob 字节；`file_symbols`/`refs_page` 真值由同一固定 pin 的
    既有固定快照基线语义哈希冻结（均在无并发预检冻结，不从并发阶段反推）。
  - 每个查询都校验固定 `snapshot_id`、路径/行/坐标/计数/oracle 语义；并行
    结果必须与无并发 oracle 一致。
- 1 个 heavy 边界重读查询：显式 `limit=20` 的高频短字面文本搜索，冻结预期
  为 partial（`complete=false`/`truncated=true`）且返回 20 项、具真实
  `candidate_files`/`scanned_files` work counters；不自动续页或重试。
- 负控：错 pin 必须单次 `409 snapshot_mismatch` 且不回落成功/不自动 repin；
  warmup 至少 1 轮丢弃；partial/busy/error 与 success 严格分开计数，不混入
  success；实际重叠只从每请求 start/end 时间戳计算，不信任自报聚合。

## 测量参数与终止条件

- 先执行 **1 个丢弃 warmup pass**（不计入 metrics），随后 **3 个 warm
  measured repeats**；每个 repeat 依次跑 `light_alone` 与 `mixed` 两个块。
- 每个块：12 light queries × 4 rounds = **48 light requests**，
  `light_concurrency=4`；所以 light_alone 共 144 requests、mixed_light 共
  144 requests。
- `mixed` 块同时启动 4 个 heavy worker，`heavy_concurrency=4`，每 worker 上限
  **8 requests**（每块最多 32、总上限 96），当 light 块完成、达到 per-worker
  上限或 phase timeout（30s）任一条件即停止；不重试、不追加工作、不无限拉高
  负载。实测每 mixed repeat 均 32 个 heavy 请求，3 repeats 共 96。
- HTTP timeout 30s；单次 phase timeout 30s；本地 loopback 隔离；资源预检
  disk free `2,630,480,146,432 B`、MemAvailable `400,615,304 KB`、256
  logical CPUs；worker 默认配置/资源限额未改。
- 公开报告 schema：`openxref-musl-mixed-read-workload-v1`；
  归档：`docs/data/musl-mixed-workload-164.results.json`（202,404 B）；
  严格 fail-closed verifier：`tools/verify_musl_mixed_report.py`。

## 实际结果（授权环境，脱敏聚合）

所有 3 个 measured repeats 的 `light_alone` 与 `mixed_light` 均 **144/144
success**（partial/busy/error 均为 0，oracle 全部通过）；`mixed_heavy` 为
**96 partial / 0 success / 0 busy / 0 error**（按冻结预期全部为有界 partial，
真实 work 字段齐全，未伪作 success）：

| 阶段/类别 | requests | success | partial | busy | error | total body bytes | p50 ms | p95 ms | p99 ms | max ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `light_alone` | 144 | 144 | 0 | 0 | 0 | 136,116 | 1.253 | 331.079 | 359.753 | 368.662 |
| `mixed_light` | 144 | 144 | 0 | 0 | 0 | 136,116 | 1.354 | 341.706 | 382.162 | 385.544 |
| `mixed_heavy`（limit=20，全部 partial） | 96 | 0 | 96 | 0 | 0 | 550,368 | 58.216 | 84.646 | 102.229 | 102.229 |

按匿名 opcode 的 `light_alone` 时延（p50/p95/max ms）：`file_window` 72 请求
`0.547/1.634/2.374`；`file_symbols` 24 请求 `1.253/2.252/2.267`；
`refs_page` 12 请求 `1.535/2.181/2.181`；`search_unique` 24 请求
`324.875/357.319/359.753`；`search_no_hit` 12 请求
`306.590/368.662/368.662`。`mixed_heavy` `heavy_search` 96 请求
`58.216/84.646/102.229`。

- **真实重叠（时间戳统计）**：3 个 mixed repeats 的 light 窗口分别
  `1049.753 / 1002.727 / 995.222 ms`；每 repeat heavy 32 请求且
  **32/32 与 light 时间区间实际重叠**，31/32 在 light 窗口内完成（首请求与
  light 几乎同起、窗口后 1 条收尾）；总 `heavy_overlapping_light=96`、
  `heavy_completed_during_light=93`，`actual_overlap=true` 全部 3 轮。
- **资源观测**：`xref serve` 进程 RSS start `242,936 KB`、peak `514,852 KB`、
  end `510,088 KB`；CPU ticks delta `3,012`（`/proc` 采样）；系统
  MemAvailable 最小 `400,430,204 KB`、磁盘可用最小
  `2,630,514,515,968 B`；无 OOM/超时/busy/error。采样为诊断观测，不是跨主机
  绝对性能/SLO 承诺。
- **控制**：错 pin `409 snapshot_mismatch`、typed 非回落、无自动 retry/repin
  全部通过；报告脱敏 allowlist self-check 通过（60 个私有标记扫描 0 泄漏）。
- **限制**：仅单一固定三仓 musl 快照与 12 light + 1 heavy 边界查询，不是全
  Android17 树/完整 workload 覆盖或 Soong/deployment；只读结果与无并发 oracle
  在同一 pin 上逐项一致；`mixed_heavy` 全部为设计预期 partial（非 success）；
  本地 loopback warm 观测不是生产 SLO；未声称独立 reviewer 访问私有环境；
  未修改生产代码/索引/资源限制。

## 公开合成 Git A/B 实跑与负控

公开合成 fixture 模式会临时生成两代 Git 提交（A/B 不同 pin/内容）、真实
`xref index`、两个固定 pin `xref serve` reader、12 light 查询（file window /
search unique / no-hit / file_symbols / refs page）+ 高频 search heavy 查询，
并实跑完整 benchmark + verifier；不依赖授权私有语料：

```bash
XREF_BIN=$PWD/target/release/xref python3 tools/test_bench_musl_mixed_workload.py -v
# 或单独实跑公开合成 fixture + verifier（每次使用新的输出路径，拒绝覆盖既有文件）
python3 tools/bench-musl-mixed-workload.py --fixture synthetic \
  --binary target/release/xref --out /tmp/musl-mixed-synthetic-public.json
python3 tools/verify_musl_mixed_report.py --report /tmp/musl-mixed-synthetic-public.json
```

`tools/test_bench_musl_mixed_workload.py` 共 **14 tests**（含真实 release CLI
公共合成 A/B smoke）：生成/verifier 公共 schema、真实时间戳重叠正控、
fake overlap（把 heavy 事件移出 light 窗口并伪造 overlap 聚合）拒绝、
light/heavy 计数交换与 summary/latency/by-opcode 篡改拒绝、partial/error
误作 success、verdict 篡改、未知/敏感字段泄漏拒绝、输出路径既有文件/
dangling symlink 拒绝、缺 artifact typed 失败零索引、配置边界（repeats<3、
warmup=0、空/超限 queries）等负控。CI package job 运行同一测试命令。

## 授权环境复跑命令（占位符；真实路径/私有配置不进入公仓）

```bash
# 须在原已授权环境只读复用既有 #146 artifact；不重新 capture/index。
# 1) 私有冻结 workload 配置只在授权环境本地保存（不提交）
#    --identity-index 指向既有 immutable artifact；--index 可为既有 artifact 的
#    临时只读副本（推荐，避免原目录 reader lease/shm 变动）；--snapshot 为固定 pin。
# 2) 公共脱敏报告写到新路径（拒绝覆盖既有文件/symlink）
python3 tools/bench-musl-mixed-workload.py --fixture authorized \
  --binary <existing-clean-musl-xref> \
  --index <temp-readonly-copy-of-existing-fixed-index> \
  --identity-index <existing-fixed-index> \
  --root <existing-authorized-source-root> \
  --snapshot <fixed-pin> \
  --config <private-frozen-workload.json> \
  --out <new-public-report.json> \
  --private-out <private-evidence.json> \
  --work-dir <private-work-dir> \
  --expect-code-commit 2c658d05d2aef609acf6c93ad8f0c3abb22d72b3 \
  --expect-binary-sha256 4ed2ba82fab62abbfe10022d1e705a542800af1ed73f4bd81fb4352e4bd63239
python3 tools/verify_musl_mixed_report.py \
  --report <new-public-report.json>
```

私有证据/真实路径、revision、query/token、pin 与原始响应只允许保留在授权
环境本地；公共报告及日志只含 public code SHA、聚合计数/时延/字节/资源、
匿名 opcode/query class、opaque aliases、typed status 与 identity boolean。
