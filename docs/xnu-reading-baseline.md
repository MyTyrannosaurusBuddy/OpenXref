# XNU 固定 revision 读取基线（#32）

本文件记录一个可公开复现的中型真实语料读取基线：固定 apple-oss-distributions/xnu
的公开 commit，从干净源码树新建临时索引，启动本地 `xref serve`，执行四条带精确
预期路径/点位的真实浏览工作流（full search → file → point xref → refs），报告样本数、
p50/p95 与错误/partial。机器可读结果归档在：

- `docs/data/xnu-reading.manifest.json`
- `docs/data/xnu-reading.results.json`

这是单客户端 L1 读取基线，不是 AOSP/OpenGrok 对比、不是并发混合负载测量，也不是
生产 SLO，更不把 resolved 比例当作语义准确率。复用本固定 checkout 与 golden 的
并发混跑基准另见 `docs/xnu-mixed-workload.md`（独立归档，不修改本单客户端归档）。

## 固定语料与边界

- 仓库：`https://github.com/apple-oss-distributions/xnu.git`
- commit：`f6217f891ac0bb64f3d375211650a4c1ff8ca1ea`（revision subject `xnu-12377.1.9`）
- 干净 checkout 校验：`git rev-parse HEAD` 必须等于固定 commit，`git status --porcelain
  --untracked-files=all` 必须为空（脚本拒绝错误 revision、修改文件或未跟踪文件）。
- 实际文件数：**5,698** 个 tracked 文件，内容总字节 **81,118,870**；内容摘要
  `sha256` = `2cff3857b1315618e4b3860e0875e4fba8901a452a943ecd55182c30189b472a`。
  摘要算法：对 `git ls-files` 排序后的路径逐项计算
  `path_utf8 + NUL + sha256(file_bytes)_hex + LF`，再取 SHA-256。
- 索引捕获诊断：walker 预排除 2 个隐藏 tracked 文件（`.upstream_base_commits`、
  `tools/lldbmacros/.lldbinit`），计数分母 `discovered_files=5,696`；成功捕获
  `5,683`（其中 `4,347` parsed、`1,336` 只有 L0 可搜索、没有 L1 parser）；跳过
  `13` 个（NUL `12`、encoding `1`、size `0`、other `0`）。预排除和不支持 L1 的
  L0 文件都不混入 skip 桶；原因优先级为 `size > nul > encoding > other`。详见
  manifest 中的 `index_summary.diagnostics`（示例路径最多每原因 3 条）。
- 边界：完整 XNU 源码树，但不是可编译内核；索引为 L1 tree-sitter heuristic，单一
  `l1` origin，无 SCIP/语义导入（`coverage.by_origin=[]`、
  `uncovered_snapshot_files=5,683`）。

## 构建与索引 identity

- OpenXref binary：commit `0063c43135539ca459d232f5203f832ddfc044a7`，`dirty=false`，
  version `0.1.0`，index format `21`，binary SHA-256
  `d4749d03cd172b5f5852e68bfd6ca71ec6840a2d46552e053ca04b7fd03fa3ed`（Linux
  `x86_64-unknown-linux-musl` release 构建）。
- 索引：全新临时输出目录、空 facts cache，`RAYON_NUM_THREADS=4`，默认
  `parse_chunk=256` / `ref_batch=100000`；`xref index --json` elapsed `172,147 ms`，
  wall `172.156 s`。
- 生成快照：`gen-1797473090256`；format `21`，extractor `42`，facts schema `2`；
  manifest SHA-256 `5990f3190ca9a3eedcc54e895f8d26ad02b751c04f419b7c957f74fc51b3ae6b`。
- 索引计数：files `5,683`、symbols `405,202`、refs `2,201,798`；语言分布
  c `3,730` / c++ `416` / make `182` / markdown `37` / mig `85` / other `1,093` /
  python `116` / shell `23` / xml `1`。该临时索引不触碰线上部署索引。

## 硬件与冷/热边界

- 主机：`10.227.192.155`，Linux 5.4.0-148-generic（Ubuntu 20.04），x86_64，
  CPU `AMD EPYC 7763 64-Core Processor`（`cpu_count=256`），RAM
  `528,179,952 KB`（约 503.7 GiB）；运行起始 load average `[15.21, 16.48, 16.81]`；
  `/home/wangxiaojian3` 开始时磁盘总量 `22,822,030,147,584 B`、可用
  `2,789,742,313,472 B`；Python `3.8.10`。
- 索引：fresh output dir，空 facts cache；索引前不删除 OS page cache。构建和
  serve 都设置 `RAYON_NUM_THREADS=4`。
- 读取测量：每次 run 启动一个全新的 `xref serve` 进程，载入刚建的临时索引。
  **OS page cache 未 drop**，所以“冷”仅指新 serve 进程相对第一个顺序 pass
  （客户端无预热）；之后执行 2 个不计入测量的已验证 warmup pass，再对每个任务
  执行 20 个顺序 measured pass（`repeats=20`，共 80 个 workflow 样本）。
- 单 Python 线程顺序发请求，每次调用用 urllib 新建 HTTP 请求，`concurrency=1`，
  采样期间不重启 server。延迟是本地 loopback 客户端端点墙钟，包含 HTTP/JSON
  解析和请求往返；p50/p95 用 nearest-rank 方法（`ceil(p*n)-1`）计算。

## 四条真实浏览任务（全部 exact path/point 校验通过）

坐标均为 API 的 0-based 行、UTF-16 列和字节范围（半开区间）；1-based 行号见
manifest。每条 workflow 依次验证：

1. `/api/v1/search`：query/limit、`complete=true`、`truncated=false`、
   `next_offset=null`，且 expected hit 的 path + 完整半开点位必须精确出现一次；
2. `/api/v1/file`：expected path、请求窗口的 `start_line/end_line`、行数、
   预期行的逐字符文本及 UTF-16 列的 symbol 精确匹配；
3. `/api/v1/xref`：`status=resolved`、`via_reference`、primary target 的
   name/kind/role 以及 definition 的完整 half-open path/line/char/bytes 点位；
4. `/api/v1/refs`：`complete=true`、`evidence_complete=true`、
   `partial_reason=null`，且 expected reference 的 path/完整点位/kind/status 精确出现。

| 任务 | full search（query / limit → expected hit） | file / point | xref 精确目标 | refs 实跑 |
|---|---|---|---|---|
| `throttle_lowpri_io_call_to_definition` | `throttle_lowpri_io` / 100 → `bsd/dev/arm/systemcalls.c` L219 C2..20 B6514..6532（35 hits, complete） | 同文件，读 41 行窗口；point 在 call 点位 | `bsd/miscfs/specfs/spec_vnops.c` L1962 C0..18 B57683..57701 definition | 10 条，`call=10`，complete/evidence_complete |
| `und_reply_struct_definition` | `UNDReply` / 100 → `osfmk/UserNotification/KUNCUserNotifications.c` L56 C7..15 B1922..1930（53 hits, complete） | 同文件；point 在 struct definition 点位 | 同文件同一点位，`struct` definition，`via_reference=false` | 2 条，`reference=1,type=1`，complete/evidence_complete |
| `kernel_thread_create_call_to_definition` | `kernel_thread_create` / 100 → `osfmk/kern/mpsc_queue.c` L176 C6..26 B5506..5526（13 hits, complete） | 同文件；point 在 call 点位 | `osfmk/kern/thread.c` L1923 C0..20 B54693..54713 definition | 6 条，`call=6`，complete/evidence_complete |
| `vn_open_definition_and_refs` | `vn_open` / 100 → `bsd/vfs/vfs_vnops.c` L160 C0..7 B6269..6276（32 hits, complete） | 同文件；point 在 definition 点位 | 同文件同一点位 definition，`via_reference=false` | 4 条，`call=4`，complete/evidence_complete |

校验结果：4/4 任务全部通过；80 个 measured workflow 全部 `success`，
`errors=0`、`partial=0`、`validation_failures=0`，`search_complete_all=true`、
`refs_complete_all=true`。每个 task 的 `observed` 响应元数据（matched hit、file
line、xref target definition、refs counts/complete）和完整 sample 延迟数组都在
`docs/data/xnu-reading.results.json`。

## 实测读取延迟（ms）

每个任务 20 个 measured 样本（warmup 之后，单客户端顺序）：

| 任务 | min | p50 | p95 | p99 | max |
|---|---:|---:|---:|---:|---:|
| `throttle_lowpri_io_call_to_definition` | 21.121 | 22.118 | 23.218 | 23.468 | 23.468 |
| `und_reply_struct_definition` | 22.664 | 23.691 | 24.464 | 24.799 | 24.799 |
| `kernel_thread_create_call_to_definition` | 46.899 | 48.449 | 51.083 | 51.195 | 51.195 |
| `vn_open_definition_and_refs` | 21.695 | 22.526 | 23.468 | 23.742 | 23.742 |
| **全部 workflow（80 样本）** | 21.121 | 23.229 | 49.322 | 51.195 | 51.195 |

按步骤汇总（每步 80 样本）：

| 步骤 | p50 | p95 | p99 | max |
|---|---:|---:|---:|---:|
| search | 19.167 | 43.656 | 45.809 | 45.809 |
| file | 0.652 | 0.898 | 1.296 | 1.296 |
| point xref | 1.387 | 1.803 | 1.920 | 1.920 |
| refs | 2.368 | 3.064 | 3.245 | 3.245 |

新 serve 进程的第一个顺序 pass（cold-first，OS page cache 未 drop）workflow
延迟分别为 `23.724 / 23.481 / 49.074 / 23.155 ms`；按上述边界只作记录，不把它
当成冷缓存或 SLO。`kernel_thread_create` 的搜索 step 较慢（约 48–51 ms），其余
三个任务约 22–25 ms；这里只记录基线，不做优化或归因结论。

## 可复跑命令

```bash
git clone https://github.com/apple-oss-distributions/xnu.git ~/decompile/xnu
git -C ~/decompile/xnu checkout --detach f6217f891ac0bb64f3d375211650a4c1ff8ca1ea
# 需要干净的 XNU checkout 和干净构建的 xref（Python 3，本地可用 xref serve）
cargo build --release --locked -p xref-cli --target x86_64-unknown-linux-musl

python3 tools/bench-xnu-baseline.py \
  --corpus ~/decompile/xnu \
  --binary target/x86_64-unknown-linux-musl/release/xref \
  --out /tmp/xnu-baseline \
  --threads 4 --repeats 20 --warmup 2 \
  --work-dir ~

cp /tmp/xnu-baseline/manifest.json docs/data/xnu-reading.manifest.json
cp /tmp/xnu-baseline/results.json docs/data/xnu-reading.results.json
python3 tools/test_bench_xnu_baseline.py -v
```

脚本会固定拒绝错误 revision、dirty/untracked 语料、不完整/截断的 search 或
refs、错误的 path/line/character/byte 点位与错误 role；`tools/test_bench_xnu_baseline.py`
的 8 项测试显式注入错误期待路径、错误 line/char/byte 点位、错误 role、缺失/偏一
reference 和 partial response，要求全部失败。CI 的 package job 已运行该测试
（不联网、不跑完整 XNU）。

## 明确未验证/限制

- 只有 L1 heuristic 索引，无 SCIP/语义 origin；不把 resolved 数当准确率。
- 只有四条人工核对的工作流，不是完整 benchmark 矩阵；不宣称覆盖所有 XNU 查询。
- 单客户端顺序请求；未测并发混合负载、取消/超时率、SLO 或资源峰值。
- OS page cache 未 drop；“cold first pass”仅是新 server 进程的首个 client pass。
- 未对比 AOSP 或 OpenGrok，不声称超越任何系统；未编译或运行 XNU。
- 结果绑定固定语料 revision、binary SHA 和临时 index identity；换 commit、配置、
  线程或 extractor 后需要重新生成基线。
