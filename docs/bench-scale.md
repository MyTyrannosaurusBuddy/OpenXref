# Synthetic scale benchmark（#32 第一阶段）

Harness：`tools/bench-scale.py`，对应测试 `tools/test_bench_scale.py`。
本基准是可复现的合成规模回归，**不是 AOSP/OpenGrok 等价或真实检索质量证明**。

混合 add/delete/rename 阶段、独立 golden、旧 pinned generation 只读检查与
extractor 42→43 差分记录见 `docs/incremental-mutations.md`
（`tools/bench-incremental-semantics.py`，复用本 harness 的测量/摘要 helper；
不替代本文件的 10k/100k 规模基线）。

## 固定基线与环境

- 基线 binary commit `a374965e7393c0721e0e9fbb4825e5aea1a73e58`，extractor 36，
  index format 21；binary sha256
  `93fccd95f45e28bc44bd2758a59aa5edd9438dd2c70c5f11862aeb03dc0ccb5b`。
- Linux WSL2（kernel `6.18.58.1-microsoft-standard-WSL2`），Intel Core Ultra 7
  255H，16 vCPU，RAM 8,132,480 KB（约 7.76 GiB），WSL 磁盘可用 893 GiB。
- `RAYON_NUM_THREADS=8`。
- seed `20261216`，generator version 2，固定 tab 分隔的 C 文件布局。
- 测量口径：每个阶段独立子进程 wall 用 Python `perf_counter`；峰值 RSS 用
  `/usr/bin/time -v` 的 `Maximum resident set size (kbytes)`；索引体积同时记录
  当前 generation bytes 和包含 retained generations/facts 的 index dir bytes。
- 缓存口径：full/clean 使用空输出目录（facts 全 miss）；no-op 和 1% change 复用
  `index/facts` 内容寻址解析缓存；1% change 后新增一 delta generation，旧 generation
  仍保留在 index 目录中。

## 复现命令

```bash
python3 tools/bench-scale.py \
  --files 10000 --seed 20261216 \
  --out ~/openxref-bench/bench-10k-a374965 \
  --binary /path/to/a374965/xref --threads 8 --force

python3 tools/bench-scale.py \
  --files 100000 --seed 20261216 \
  --out ~/openxref-bench/bench-100k-a374965 \
  --binary /path/to/a374965/xref --threads 8 --force
```

集合相关测试（`XREF_BIN` 存在时运行小规模端到端 smoke）：

```bash
XREF_BIN=/path/to/a374965/xref python3 tools/test_bench_scale.py -v
```

测试 9 项：determinism/1% selection/golden queries、50-file 真实 binary smoke、
no-op 新 generation false-success、change 未发布新 generation、index 非零退出、
缺失产物、顶层为 `[]` 的非法 manifest；失败时 `results.json` 为 `status=failed`
且非零退出。CI package job 使用已构建的 release binary 运行同一命令。Harness
明确将 no-op CURRENT 不变、1% change 发布新 generation 且 files 数匹配作为验收
gate，并记录各阶段 facts 计数；读取 CURRENT/manifest 在退出码检查之后，产物
缺失、编码/JSON 非法或顶层非对象都转为可读失败。

每次运行输出 `manifest.json`（工具/环境/corpus digest/缓存口径）和
`results.json`（阶段耗时/峰值 RSS/索引字节/查询/增量对拍）。本次结果归档于
`docs/data/bench-10k-a374965.*` 和 `docs/data/bench-100k-a374965.*`。1M 为 opt-in
（需 `--allow-1m`），本轮**未运行**。

## 语料

每个文件包含普通函数/调用、高频 `hotspot_token`、每 10 个文件一个同名
`shared_handler` 定义；每 500 个文件一个 120 函数的“大文件”；每 37 个文件含
UTF-8 中文/emoji 注释与函数名；1% 文件在 no-op 后追加确定性变更。

| 规模 | 文件数 | 字节数 | corpus digest sha256 |
|---|---:|---:|---|
| 10k | 10,000 | 2,587,215 | `16ef428680a4dd494b3947a924116a6a0699093fd9c8ae32047936e8f565d750` |
| 100k | 100,000 | 26,299,501 | `699b45685da7883844d0fabb8e27797ae53c3ed08f75cd3b2acb20ec2d07cf28` |

1% 变更：10k 修改 100 文件，100k 修改 1,000 文件；变更为追加固定 marker/函数。

## 实际结果

| 规模 | 阶段 | wall | 峰值 RSS | facts | 当前 generation bytes | index dir bytes |
|---|---|---:|---:|---|---:|---:|
| 10k | full | 13.14 s | 105,896 KB | 0 hit / 10,000 miss | 35,372,834 | 60,846,098 |
| 10k | no-op | 0.36 s | 14,084 KB | 无解析输出；generation 未变 | 35,405,602 | 60,878,866 |
| 10k | 1% change | 7.62 s | 107,952 KB | 9,900 hit / 100 miss | 31,369,131 (delta) | 94,332,987 |
| 10k | clean rebuild | 12.83 s | 105,892 KB | 0 hit / 10,000 miss | 35,425,681 | 60,925,724 |
| 100k | full | 118.07 s | 856,084 KB | 0 hit / 100,000 miss | 365,146,393 | 621,371,969 |
| 100k | no-op | 2.49 s | 86,036 KB | 无解析输出；generation 未变 | 365,179,161 | 621,404,737 |
| 100k | 1% change | 68.18 s | 868,708 KB | 99,000 hit / 1,000 miss | 324,677,178 (delta) | 967,075,417 |
| 100k | clean rebuild | 88.39 s | 857,356 KB | 0 hit / 100,000 miss | 365,556,075 | 622,051,458 |

说明：1% change 的 generation bytes 更小是因为它包含 delta `content.bin` 和
新的 transcript segment，旧 generation 保留在目录中；directory bytes 反映完整保留
成本。no-op 后 SQLite 文件有少量页/元数据变化，故 100k dir bytes 略增。

## 增量 vs clean rebuild 对拍

两次规模均 `status=success`：

- normalized manifest 一致：format/extractor/files/symbols/refs 相同；
- 规范化逻辑表 digest 一致（`files`、`symbols`、`symbol_locations`、`refs`、
  `ref_targets`，忽略 snapshot-local id/timing/generation）；10k combined
  `4b7f7580a146fbb3fbae115b907ce0e71588b5dc67d7bf2203d609b4f5eea883`，
  100k combined `cd02dcf45c407f781382cc00e3933ae694fe9f5743d76c768d8bf8a9f8d006c0`；
- 6 个代表查询（rare symbol、重复名、高频词、Unicode、path filter、no-hit）在
  incremental 与 clean 上规范化 JSON（去掉 `snapshot_id`/`generation`）完全一致，
  且 golden 预期全部满足：rare 2 hits，duplicate/high-frequency/unicode/path 各
  >=1，no-hit 0。

查询耗时（CLI 含进程启动 + snapshot open，不是 warm server SLO）：

| 查询 | 10k wall / hits / candidates / scanned | 100k wall / hits / candidates / scanned |
|---|---|---|
| rare_symbol | 0.107 s / 2 / 280 / 280 | 0.204 s / 2 / 2,809 / 2,809 |
| duplicate_symbol | 0.136 s / 100 / 10,000 / 92 | 0.315 s / 100 / 100,000 / 92 |
| high_frequency | 0.129 s / 100 / 10,000 / 51 | 0.300 s / 100 / 100,000 / 51 |
| unicode | 0.100 s / 100 / 10,000 / 3,738 | 0.262 s / 100 / 100,000 / 3,738 |
| path_filter | 0.116 s / 100 / 10,000 / 92 | 0.278 s / 100 / 100,000 / 92 |
| no_hit | 0.105 s / 0 / 271 / 271 | 0.186 s / 0 / 2,703 / 2,703 |

## 限制（未测/未覆盖）

- 合成语料，不代表 AOSP、真实项目分布或 OpenGrok 体验对比。
- 1M 未运行；仅允许 `--allow-1m` opt-in，需自行确认 WSL 内存 7.76 GiB/磁盘容量。
- 未测大型真实仓库、混合查询负载、长时间 serve 内存与 warm-server p95/SLO。
- no-op 未打印 facts 计数；其 generation 未变且 wall/RSS 已记录。
- 本阶段未改 parser/search/index 核心；只新增基准脚本、测试与归档结果。
