# 全文搜索复用固定快照候选顺序（公开、可复现、#168）

本文档说明 #168 对 `Searcher::search_with_checkpoint_metrics` 候选排序路径的
优化、边界语义保持、公开合成 benchmark 方法与 10k/100k 实跑证据，以及
如何复跑/验证。**不修改**索引格式（仍为 22）、HTTP/CLI JSON schema、regex
cache、查询规划、并发参数或私有环境；也不改动 `#164`、`#166` 的归档与
`docs/data/search-latency-attribution-166.results.json`。

本次新增公开归档：`docs/data/candidate-order-168.results.json`（schema
`openxref-candidate-order-168-v1`，含 12 个冻结查询 × 10k/100k × baseline/
candidate 双 probe 的逐 run 原始 wall/phase/counters/work/outcome/hit digest、
oracle 独立校验、precompute 内存/加载成本与 parity 字段）。

## 算法与语义边界

### 加载时一次性预计算（不进入查询 timed phase）

`SnapshotData` 在 snapshot load 时已经需要构建确定性 `(path, id)` 顺序的
`file_scan_order: Vec<i64>`；#168 在此基础上把旧 `doc_to_file:
HashMap<u32, i64>` 替换为：

- `doc_order_rank: HashMap<u32, u32>`：`doc_id -> file_scan_order` 下标。
  `file_scan_order[rank]` 就是原 file id；AST 候选规划通过同一个
  `file_id_for_doc` helper 得到完全相同的 file id。
- `CandidateOrderStats`（`Searcher::candidate_order_stats()` 公开只读
  accessor）：记录 `file_scan_order` 条目/估算堆字节、`doc_order_rank` 条目/
  估算堆字节、一次性 `order_sort_ns`（排序固定顺序）与
  `rank_map_build_ns`（构建 rank map）以及两者之和 `precompute_ns`。
  这些都是加载时一次性成本，不在任何查询 phase 内。

实现位于 `crates/xref-index/src/search.rs`；固定顺序的加载排序改在
`metas.sort_by(|a,b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)))`
上完成，不再在 HashMap `files` 上反复查找 path 比较，顺序与旧 `(path,id)`
完全一致。

### 查询时排序

`search_with_checkpoint_metrics` 的候选来源变成 `CandidateFileOrder`：

- **full-scan**（`candidate == None`）：直接迭代
  `snapshot.file_scan_order` 切片，不分配、不 collect、不排序、不比较
  path；开始扫描前没有任何 O(F) 预处理，`limit`/deadline 可以在前几个文件
  就停下。
- **finite candidate**：对候选 `HashSet<u32>` 的每个 doc id 做一次 O(1)
  `doc_order_rank` 查找，收集 `u32` rank，`sort_unstable()` 整数排序（严格
  `O(C log C)`、无 path 哈希/字符串比较），再用
  `file_scan_order[rank]` 取回原 file id。空候选/稀疏候选只处理 C 个候选，
  绝不扫描 F 个 snapshot 文件。因为 rank 就是固定 `(path,id)` 顺序的排名
  （路径唯一，id tie-break 已固化在加载顺序中），输出顺序、计数、过滤、
  cap、K/K+1、deadline checkpoint 位置与旧实现逐位一致。

### opt-in 指标与默认路径

`SearchPhaseMetrics` 新增仅 opt-in instrumented 路径填充的语义计数器（默认
`search`/HTTP/CLI 不改变 schema 也不输出）：

- `candidate_order_full_scan_direct: bool`：full-scan 是否走了直接固定顺序。
- `candidate_order_rank_lookups: usize`：有限候选 doc->rank 查找次数；full-scan/
  空候选为 0，有限候选等于候选数。
- `candidate_order_sorted_files: usize`：有限候选排序键数；full-scan/空候选
  为 0，稀疏候选只等于自身数量，稠密候选等于 C。

这些值在 `candidate_order_ns` 计时结束后由已算出的候选集大小/rank 长度
写入，不触发任何额外全表扫描，也不改变 phase 边界（`candidate_order_ns`
仍包住 path/neg filter 编译、候选组装/排序，和 `#166` 一致）。选择/超集/
content/verify/hit/final sort 以及 `SearchDeadlineExceeded` 检查位置全部
保持原有语义。

## 公开入口与测试

- Rust 单元/集成测试：
  - `crates/xref-index/tests/candidate_order_reuse.rs`
    - 真实临时 Git 仓库 A/B 两个 committed generation，随后在 worktree
      留下 dirty 修改与未跟踪 future-C 文件；用
      `git ls-tree -r -z` + `git cat-file --batch` 读取原始 blob 做独立
      oracle（不读 worktree），逐字段比较完整 `SearchOutcome`、hits 顺序、
      byte/UTF-16 坐标、snippet/highlight、`candidate/scanned/content_read`/
      bytes/`files_matched`/`truncated`/`full_scan`/non-ASCII superset 与
      candidate-order work 计数；覆盖 close paths、Unicode/Kelvin、混合大小写、
      include/exclude/lang 组合过滤、短 query full-scan、稀疏 1 / 零候选、
      全文件稠密候选、path filter、单文件 510 cap→500、K/K+1 exact limit、
      A/B/dirty/future-C 不可见与 default/deadline/checkpoint/metrics parity。
    - 512 文件 counting/observer 测试：用公开 `candidate_order_stats()` 与
      opt-in counters 证明 sparse=1 时 `rank_lookups=sorted_files=1`、zero=0
      时 0/0（均远小于 F=512）、短 query full-scan `full_scan_direct=true` 且
      0/0 并可在 limit 处提前停，稠密候选精确 512/512 与固定 path 顺序。
  - `crates/xref-index/src/search.rs` 单测覆盖 `CandidateFileOrder` 的固定切片
    与 rank 迭代。
  - 既有 `search_phase_metrics` / `ast_candidates` / `e2e` 等测试全量保留并
    通过（见“测试命令”）。
- 新增 opt-in 探针：`crates/xref-index/examples/candidate_order_probe.rs`
  （schema `openxref-candidate-order-probe-v1`），只读 immutable 打开指定
  pinned generation，输出 per-run wall/phase/counters/work/outcome/hit digest、
  `snapshot_load_ns` 与 `candidate_order_stats`；不读/改 `CURRENT`、不建
  WAL/SHM sidecar。
- 新增 Python harness：`tools/bench-candidate-order.py`（复用 `#166`
  `bench-search-latency.py` 的公开 fixture 生成器、raw Git blob oracle 与
  查询语义，并在冻结查询集末尾增加一个公开 `zero_candidate_case_sensitive`
  零候选 query）。严格 allowlist 校验器独立从参数重建 fixture blobs/oracle，
  强制 `parameters.sizes` 与报告 sizes 是同一严格有序正整数列表
  （`parse_sizes` 对输入顺序归一排序），拒绝既有文件、目录、symlink（含
  dangling/祖先）和 Windows 保留设备名，使用 `O_EXCL` 只写新文件。
- 负控测试：`tools/test_bench_candidate_order.py`（输出路径保护、probe
  identity/args/work/stats 篡改拒绝、report oracle 独立重算、逐字段篡改、
  sizes 身份与 `parse_sizes` 归一/非法值拒绝）。

## 固定方法与本机实跑（2026-12-25）

### 构建与身份

baseline 与 candidate 都在同一 Windows 主机上从干净 checkout 构建
（`dirty=false`）：

- baseline：按 `85401c079bacf82361c4d5d51829add8220a500b` 干净构建的
  `xref.exe` 与 `search_phase_probe.exe`（同 #166 报告的 clean baseline）：
  - `xref.exe` SHA-256
    `29fe47f0c1b5474587146343e1dad501a379db7b131fde07582dc2d21ecb7d2f`
  - `search_phase_probe.exe` SHA-256
    `dc55118acd2bbb1b78a3469ef8fb153ca664dda4a5b651fc7bd62722f8a3166f`
  - build-info：`version=0.1.0`、`commit=85401c079bacf82361c4d5d51829add8220a500b`、
    `dirty=false`、`index_format=22`
- candidate：从本票实现 commit
  `976ccb62ac535b090de52fb745c73feb6146327c` 的干净 detached worktree 构建
  （`dirty=false`）：
  - `xref.exe` SHA-256
    `f4f4e45be9ea7613ce6fd44110795438eca5ff1cfed8a85ece6c8a3116cb1a2a`
  - `candidate_order_probe.exe` SHA-256
    `cdb262607e4c37bddd566f310f8f2eeb679dd76d7619ad7ee577bc6c7929cd52`
  - build-info：`version=0.1.0`、`commit=976ccb62ac535b090de52fb745c73feb6146327c`、
    `dirty=false`、`index_format=22`
  - report 与本文档在实现 commit 之后随报告 commit 加入，不改变二进制
    build-info；harness 严格拒绝 dirty 二进制和与 baseline 相同 commit 的
    candidate，并校验 probe 的 build-info/SHA 与二进制一致。
- 公开命令（`<baseline-src>` / `<candidate-src>` 分别指向上述干净
  checkout；`--out` 必须是树外新文件，不接受既有文件或 symlink）：

```bash
cargo build --release --locked -p xref-cli
cargo build --release --locked -p xref-index --example candidate_order_probe
python3 tools/bench-candidate-order.py \
  --baseline-binary <baseline-src>/target/release/xref.exe \
  --baseline-probe <baseline-src>/target/release/examples/search_phase_probe.exe \
  --binary <candidate-src>/target/release/xref.exe \
  --probe <candidate-src>/target/release/examples/candidate_order_probe.exe \
  --sizes 10000,100000 --repeats 3 --warmup 1 \
  --seed 166166 --non-ascii-ratio 0.25 \
  --out <new-tree-external-report.json>
```

- 运行环境：本机 Windows 11 AMD64、16 logical CPU、约 31.4 GiB RAM、可用
  内存约 6.1 GiB、磁盘可用约 91.1 GiB（诊断记录，不是性能承诺）；全部
  oracle/identity/parity/no-double-count/work 校验通过，report controls 全
  `true`。

### 预计算内存与加载成本（一次性，probe 12 次调用的 p50）

| 规模 | file_scan_order 估算 | doc_order_rank 估算 | 合计估算 | 旧 doc_to_file 对照估算 | order_sort_ns p50 | rank_map_build_ns p50 | precompute_ns p50 | snapshot_load_ns p50 |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 10k | 80,000 B | 129,024 B | 209,024 B（约 204 KiB） | 旧合计约 266,368 B（-57,344 B） | 0.204 ms | 0.150 ms | 0.353 ms | 26.475 ms |
| 100k | 800,000 B | 1,032,192 B | 1,832,192 B（约 1.75 MiB） | 旧合计约 2,290,944 B（-458,752 B） | 2.042 ms | 1.932 ms | 3.993 ms | 316.766 ms |

说明：内存是 Rust `Vec`/`HashMap` capacity 公式估算（非 RSS）；旧
`HashMap<u32,i64>` 对照用同一 HashMap capacity 乘 `4+8+1` 字节，新
`HashMap<u32,u32>` 乘 `4+4+1`，因此永久结构反而净减少约 56 KiB / 448 KiB。
`order_sort_ns` 是原本就存在的固定顺序排序（这里单独计量），
`rank_map_build_ns` 是 #168 新增的 O(F) rank map 构建；`snapshot_load_ns`
是 probe 调用 `open_generation_immutable` 的整次 snapshot open（含 SQLite/
segment 校验），仅作上下文，不是纯 precompute。

### 100k 实跑结果（in-process probe，warm，3 measured repeats p50）

| query | baseline wall p50 | candidate wall p50 | baseline normal wall p50 | candidate normal wall p50 | baseline candidate_order p50 | candidate candidate_order p50 | candidate_order work（direct / lookups / sorted） | cand/scan |
|---|---:|---:|---:|---:|---:|---:|---|---|
| `unique_case_insensitive` | 28.750 ms | 16.202 ms | 28.553 ms | 13.029 ms | 14.088 ms | 0.925 ms | false / 25,000 / 25,000 | 25,000 / 25,000 |
| `unique_case_sensitive` | 0.310 ms | 0.301 ms | 0.310 ms | 0.294 ms | 0.000 ms | 0.000 ms | false / 1 / 1 | 1 / 1 |
| `case_sensitive_no_hit` | 0.299 ms | 0.293 ms | 0.301 ms | 0.301 ms | 0.000 ms | 0.000 ms | false / 1 / 1 | 1 / 1 |
| `absent_no_hit` | 29.786 ms | 16.658 ms | 28.005 ms | 12.998 ms | 16.055 ms | 0.991 ms | false / 25,000 / 25,000 | 25,000 / 25,000 |
| `short_full_scan` | 90.214 ms | 0.080 ms | 85.054 ms | 0.096 ms | 90.050 ms | 0.000 ms | **true / 0 / 0** | 100,000 / 101 |
| `high_frequency_limit` | 93.675 ms | 4.514 ms | 90.290 ms | 4.492 ms | 90.490 ms | 1.948 ms | false / 100,000 / 100,000 | 100,000 / 21 |
| `per_file_cap` | 21.240 ms | 7.618 ms | 19.510 ms | 6.223 ms | 16.181 ms | 1.121 ms | false / 25,001 / 25,001 | 25,001 / 8,335 |
| `path_filter` | 100.427 ms | 4.574 ms | 91.310 ms | 4.719 ms | 97.565 ms | 2.036 ms | false / 100,000 / 100,000 | 100,000 / 8 |
| `unicode_kelvin_positive` | 32.453 ms | 17.029 ms | 29.069 ms | 13.395 ms | 17.607 ms | 1.014 ms | false / 25,000 / 25,000 | 25,000 / 25,000 |
| `unicode_kelvin_case_sensitive_no_hit` | 0.361 ms | 0.390 ms | 0.361 ms | 0.519 ms | 0.000 ms | 0.000 ms | false / 1 / 1 | 1 / 1 |
| `literal_dot_negative_control` | 29.358 ms | 16.485 ms | 26.751 ms | 12.932 ms | 14.512 ms | 0.962 ms | false / 25,000 / 25,000 | 25,000 / 25,000 |
| `zero_candidate_case_sensitive` | 0.006 ms | 0.007 ms | 0.007 ms | 0.008 ms | 0.000 ms | 0.000 ms | **false / 0 / 0** | 0 / 0 |

10k 同趋势（p50）：`short_full_scan` wall 3.592→0.071 ms（candidate_order
3.455→0.000 ms）；`high_frequency_limit` 4.117→0.712 ms（3.604→0.167 ms）；
`path_filter` 4.909→0.603 ms（4.280→0.181 ms）；`per_file_cap` 1.469→0.764 ms
（0.777→0.044 ms）；2.5k/25k 候选查询 `candidate_order` 约降到原来的 5%–7%；
10k 稀疏 1 候选/零候选 wall 0.006–0.049 ms，100k 1 候选约 0.3–0.5 ms，属于
噪声区间，不宣称加速。每个 query 每个 side 的 p95/max/min 与全部 raw samples 在
`docs/data/candidate-order-168.results.json` 的 `wall_ns`、`normal_wall_ns`、
`candidate_order_ns` 与 `runs` 中。

**证据结论（仅此公开合成环境）**：

- **full-scan 不再重建/比较 N 条 path**：100k `short_full_scan`
  `candidate_files=100000` 但 `candidate_order_work` 为
  `full_scan_direct=true, rank_lookups=0, sorted_files=0`，`candidate_order_ns`
  p50 从 90.050 ms 降到 0.0001 ms（100 ns），wall p50 90.214→0.080 ms；且只扫描
  101 个文件（limit=20 + K+1 probe）就停。
- **finite candidate 有界排序工作**：25k 候选（`unique_case_insensitive`/
  `absent_no_hit`/Kelvin/literal dot）与 100k 候选（`high_frequency_limit`/
  `path_filter`）work counter 精确等于候选数（含非 ASCII superset 追加后的
  候选集），`candidate_order_ns` p50 分别从 14.1–17.6 ms 降到 0.925–1.014 ms、
  从 90.5–97.6 ms 降到 1.948–2.036 ms；wall p50 同向下探。
- **sparse/zero 不扫 F**：`unique_case_sensitive` 仅 1 次 lookup/1 个排序键，
  `zero_candidate_case_sensitive` 为 0/0、`candidate_files=0`、
  `scanned_files=0`、`content_read_bytes=0`，wall 约 0.006 ms（10k/100k 同
  量级），与 100k F 无关。
- **精确语义 parity**：12 个查询 × 2 规模上 baseline/candidate 的 hits 列表、
  full hits SHA-256、counters、page outcome、search outcome、逐 run
  counts/outcome 全部相等（`parity` 全 true）；两侧每个 run 都与独立由冻结
  参数重算的 raw Git blob oracle 完全一致；所有 phase sum ≤ wall；controls
  `oracle_passed`、`exact_baseline_candidate_parity`、`phase_no_double_count`、
  `candidate_order_work_verified` 全 true。
- **诚实边界**：`unique_case_sensitive`、`unicode_kelvin_case_sensitive_no_hit`、
  `zero_candidate_case_sensitive` 这类 0/1 候选微查询本来就在约 0.01–0.5 ms
  噪声区间，candidate 不保证每个微查询都更快（如 100k
  `unicode_kelvin_case_sensitive_no_hit` wall 0.361→0.390 ms，属噪声）；收益
  来自消除大候选集的 path 重排与 full-scan 的全量排序。

## 限制

- **环境诊断，不是 SLO**：单机 warm 缓存、单进程顺序 probe、无并发、无冷页
  缓存、无 HTTP/MCP/写路径；不同机器/负载/冷缓存不可直接比较。phase 计时
  为顺序互不重叠 bucket，sum 可能小于 outer wall（checkpoint/observer
  开销），逐 run 校验不超过 wall。
- **fixture 性质**：公开合成 tiny-file（10k 约 2.13 MB、100k 约 21.29 MB）
  与 12 条固定查询，不是真实代码库文件大小/语言/磁盘 I/O 分布；不代表
  AOSP/私有语料或 `#164` musl 并发读负载（报告不声称解释 `#164`）。
- Baseline `#166` probe 没有 #168 work counter/precompute stats，因此这两项只
  对 candidate 记录；baseline 旧排序行为由代码路径、baseline phase 计时与
  baseline/candidate 精确 outcome/hits/counters 对照证明。
- Candidate 二进制由干净 detached worktree 在实现 commit `976ccb6...` 构建
  （`dirty=false`）；报告中的 `candidate_binary.build_info.commit` 即该实现
  commit，报告与文档本身在后续 commit 加入。
- 报告 allowlist 不包含私有路径、fixture Git revision、原始 query 文本或
  源码 snippet；hits 仅保留公开合成相对路径与坐标/哈希。

## 测试与复现命令

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked -p xref-index --test candidate_order_reuse \
  --test search_phase_metrics --test ast_candidates --test e2e
cargo test --locked -p xref-index   # full lib + integration tests
cargo test --locked -p xref-server --test api_v1 --test search_deadline --test search_ast
cargo test --locked -p xref-cli --test cli_json
python3 tools/test_bench_search_latency.py -v
python3 tools/test_bench_candidate_order.py -v
```
