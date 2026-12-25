# 全文搜索单次查询延迟归因（公开、可复现、opt-in，#166）

本文档说明 opt-in 的全文搜索单查询 phase 计时/计数诊断路径、公开合成
fixture harness 与本次 10k/100k 实跑证据。**不修改**默认生产 `search`/
HTTP/CLI/索引语义、排序、limit/cap 或资源预算；不修改既有归档（`#164`、
`docs/data/*` 其他文件）；不把诊断结果包装成生产 SLO，也不声称能解释
`#164`、私有语料或 AOSP 规模结果。

本次新增公开归档：
`docs/data/search-latency-attribution-166.results.json`（schema
`openxref-search-latency-attribution-v2`，含逐 query 逐 repeat 原始
wall/phase/counter/outcome/full-hit-digest/oracle 证据）。

## 公开入口

- Rust 库（opt-in，默认路径不调用）：
  `Searcher::search_with_phase_metrics(&self, q: &Query, limit: usize) -> Result<(SearchOutcome, SearchPhaseMetrics)>`
  （`crates/xref-index/src/search.rs`；`SearchPhaseMetrics` 从 crate 根 re-export）。
  默认 `search` / `search_with_deadline` / `search_with_checkpoint` 与 metrics
  变体走同一实现，除传入 `None` 指标外语义完全一致。
- 快照元数据缓存：`SnapshotData` 在加载时一次性构建排序后的
  `non_ascii_doc_ids` 并暴露 `Searcher::non_ascii_file_count()`；非 ASCII
  数量/列表不再在每次查询或 timed plan 内扫描全部 snapshot files。
- Rust 独立探针（通过新增 opt-in `Searcher::open_generation_immutable`
  以 `mode=ro&immutable=1` 真正只读打开给定 index + 显式 snapshot，不读取/
  改写 `CURRENT`、不生成 `-wal`/`-shm`）：
  `crates/xref-index/examples/search_phase_probe.rs`。输出 schema
  `openxref-search-phase-probe-v2`，包含 CLI 同源 build identity
  (version/commit/dirty/index_format)、probe 可执行文件 SHA-256、
  snapshot/query/limit/warmup/repeats、逐 repeat 原始 wall/phase/counter/
  outcome/full-hit-digest，以及配对 normal-path wall（仅测量证据，不作阈值）。
- Python 公开可复现 harness：`tools/bench-search-latency.py`。
- Python 测试/负控：`tools/test_bench_search_latency.py`。
- Rust 集成测试：`crates/xref-index/tests/search_phase_metrics.rs`。

## 固定方法

1. **确定性公开合成 fixture**：固定 seed（默认 `166166`）与可控非 ASCII
   比例（默认 `0.25`，支持 `0..=1`）；非 ASCII 文件含中文注释与 Kelvin 符号
   (`U+212A`) 标记，ASCII 文件保持纯 ASCII。`--sizes` 默认 `10000,100000`
   （也支持显式更小规模，例如 `60,120`）。生成真实临时 Git 仓库并通过确定性
   `git fast-import` 单次提交（raw blob 字节与文件逐字节一致，公开
   `fixture.manifest_sha256` 由按路径排序的 `path + NUL + size + NUL +
   sha256(raw) + LF` 计算，verifier 可按 seed/size/ratio 重新计算校验）。
2. **真实索引**：通过干净环境执行 `xref index <repo> --out <index> --json`，
   记录 binary `build-info`（version/commit/dirty/index_format）、SHA-256、
   probe SHA-256/identity、fixture 文件/字节/非 ASCII 数量/seed/manifest
   digest/resource 预检与索引文件/字节数。资源/磁盘不足或规模超出支持上限
   返回 typed `insufficient_disk` / `insufficient_memory` /
   `insufficient_resources`，不会先创建大 fixture。CLI 与 probe 的 build
   identity/args/schema/keys 必须完全绑定一致，否则 typed 拒绝且不写报告。
3. **冻结小查询集**（11 条，报告只出现固定 id/category，不含原始 query 文本）：
   - 大小写敏感/不敏感唯一命中（≥3 字节）与大小写敏感 no-hit；
   - ≥3 字节不存在文本 no-hit；
   - 2 字节短查询 full-scan；
   - 高频文本 limited/partial（`limit=20`）；
   - 单文件高密度 cap/partial（fixture 510 次匹配，冻结 limit=200 兼容 CLI
     JSON 上限；oracle 同时验证 `PER_FILE_MATCH_CAP=500` 的 500 命中边界）；
   - 可选 path filter（只命中 `src/alpha/`）；
   - Unicode case-fold Kelvin `U+212A` 正控 + 大小写敏感 no-hit 负控；
   - 字面量 `.` 特异性负控（只命中 `LIT166A.B`，不命中 `LIT166AXB`）。
4. **warmup + ≥3 次 measured repeat**：默认 1 次 warmup 丢弃、5 次 measured
   （最小强制 3 次），报告 `p50`/`p95`/`max`/`min` wall ns、全部 raw samples
   与逐 repeat 原始记录；聚合值可由 raw runs 独立重算并校验。
5. **in-process phase 采集**：若可发现 `search_phase_probe`（或 `--probe`
   / `XREF_PHASE_PROBE` 指定），在每个 fixture 上用只读
   `Searcher::open_generation_immutable` + `search_with_phase_metrics` 采集
   9 个 phase ns、语义计数与配对 normal `search` wall；probe 不可用时
   fallback 到 `xref search --json` 进程 wall（包含进程启动/加载，明确标记
   `cli_process_wall` 与 `phase_breakdown_unavailable`，无 phase/counter 细分，
   attribution 为 `insufficient_to_attribute`）。
6. **独立 raw Git blob oracle + 精确搜索模拟**：通过 `git ls-tree` +
   `git cat-file --batch` 读取提交对象原始 blob（不读工作树），独立模拟
   ASCII-lowercase trigram 候选、非 ASCII superset、path filter、扫描顺序/
   停止条件、per-file cap、全局 limit/partial/cap 语义，计算精确命中集合、
   顺序、`start_byte`/`end_byte`、1-based `line`/byte `col`、0-based UTF-16
   `start_line`/`start_character`/`end_line`/`end_character`、snippet/
   highlight、`complete`/`truncated`/`next_offset`，以及**精确**的
   `candidate_files`/`scanned_files`/`content_read_files`/
   `content_read_bytes`/`files_matched`/`hits_returned`/`non_ascii_files`/
   `non_ascii_superset_applied`/`full_scan`/`truncated`。校验是完整精确比较
   （数量、顺序、每个坐标/字段、paging 状态、每 run 计数），不是只检查前缀。
7. **公开报告 allowlist**：嵌套结构严格白名单与一致性校验；不含私有路径、
   fixture Git revision、原始 query 文本或源码 snippet；hit 只含合成相对
   路径与坐标。输出仅新建文件：`--out -` 默认 stdout；拒绝既有文件/目录/
   symlink（含 dangling symlink）、symlink 祖先路径、Windows 保留设备名
   （`CON`/`NUL`/`AUX`/`PRN`/`COM1..9`/`LPT1..9` 及带后缀/尾随空格点形式）、
   缺失父目录；使用 `O_EXCL` 写入，绝不覆盖。

## Phase 边界、内容字节与 no double-count 解释

`search_with_phase_metrics` 的 9 个 phase 是**顺序、互不重叠**的 elapsed
bucket，包住既有工作：

1. `regex_compile_ns`：仅查询 regex 编译。
2. `candidate_trigram_eval_ns`：仅 constraint 构造与 trigram 候选求值。
3. `non_ascii_superset_ns`：仅实际执行的大小写不敏感 non-ASCII superset
   扩展（`candidate.is_some()` 且快照存在非 ASCII 文件）；大小写敏感、
   full-scan 或全 ASCII 快照恒为 0，绝不伪造 sweep。
4. `candidate_order_ns`：path/neg filter 编译、候选 id 组装与确定性排序。
5. 每候选 `candidate_filter_ns`：path/lang/neg 过滤。
6. `content_read_ns`：从 mmap content pack 取逻辑内容并构造 UTF-8 视图/
   line starts。
7. `verify_match_ns`：完整查询 regex 验证。
8. `hit_collect_ns`：hit 收集、snippet 与文件内排序。
9. `final_sort_ns`：最终 path→line→col 排序。

`content_read_bytes` 是**逻辑捕获 content pack 字节数（mmap 读取），不是
磁盘 I/O 字节**。公开合成 fixture 中全部捕获 blob 可读：每个 run 和聚合
必须满足 `content_read_files == scanned_files <= candidate_files <=
fixture.files`、`scanned_files == 0 => content_read_bytes == 0`、
`content_read_bytes == oracle.expected_content_read_bytes`（独立由 raw
Git blob/manifest 扫描集求和），且 `content_read_files == 0 ==>
content_read_bytes == 0`；负控覆盖零文件+巨大字节、bytes 高报/低报、计数
超 fixture、首 repeat 计数篡改、聚合不一致、缺失字段/run 数不一致、
wall/phase/digest/oracle 篡改、probe identity/pin/query/warmup/limit/
schema 错配。

checkpoint/deadline 判断与 observer 开销在 phase 之外，因此 phase 之和通常
略小于外层 wall；probe/harness 对每个 measured run 校验
`sum(phase_ns) <= wall_ns + 小容差`，任何重叠/重复计时会触发
`phase_counters_inconsistent`。计数是语义工作量不是时间；不要把 phase 或
计数相加为延迟。配对 normal-vs-instrumented same-library wall 仅作为
observer overhead 描述证据（逐 query/per-run 记录 normal wall、delta、
ratio），明确**不作通过阈值**。

## 固定断言与负控摘要

- **默认/metrics parity**：`search`、`search_with_deadline(None)`、
  `search_with_checkpoint(false)` 与 `search_with_phase_metrics` 的
  outcome/hits/flags 完全一致（Rust + Python）。
- **计数不变量与区分**：
  `candidate_files >= scanned_files >= content_read_files`，
  `files_matched <= scanned_files`，`hits_returned == outcome.hits.len()`，
  `full_scan` 时 `candidate_files == 文件总数`；path filter 证明
  candidate > scanned == content_read；短查询证明 full-scan 三项全等于文件数。
- **Unicode case-fold/Kelvin**：大小写不敏感 ASCII 查询 `kelvin...` 必须命中
  含 Kelvin `U+212A` 的非 ASCII 文件（非 ASCII superset 生效），大小写敏感
  同一查询无命中；非 ASCII 字面量大小写不敏感查询保守 full-scan 且命中。
- **cap/partial/order/坐标**：单文件 >500 次匹配返回前 500、标记 truncated；
  高密度文件 limit=200 返回精确前 200 且 `complete=false`/`truncated=true`/
  `next_offset=200`；多文件多行命中按 path→line→col 排序；多字节 UTF-8 行
  byte/UTF-16 坐标精确；短查询 full-scan；exact-limit 不误报 truncated。
- **P1 专项**：全 ASCII absent literal 在 10k/100k 规模与大小写敏感/不敏感
  两种模式下均 `non_ascii_files=0`、`non_ascii_superset_applied=false`、
  `non_ascii_superset_ns=0`、candidate/scanned/content/bytes 全 0；混合
  ratio 的 case/filter controls 验证 superset 只在需要时发生；case-sensitive
  zero-candidate 的 `non_ascii_superset_ns` 精确为 0；编译/trigram 求值/
  superset/collect/sort phase 分别独立计时（case-sensitive 零 sweep 时
  `regex_compile_ns > 0` 而 `non_ascii_superset_ns == 0`）。
- **P2 专项**：probe identity/args/schema/keys 严格绑定，错 version/commit/
  sha/pin/query/limit/warmup=0/warmup/repeats/缺失/多余字段/run 顺序/
  count/outcome/phase sum/digest 均拒绝且不附着到 CLI identity 或写报告；
  public report verifier 逐 run/聚合重算 wall、normal wall、observer
  overhead、phase stats，检查 oracle/计数/manifest digest/content 一致性与
  边界，并拒绝上述篡改与泄漏。
- **离线 verifier 独立重算 oracle**：`validate_public_report` 不再信任报告
  自报的 `oracle_passed`/`oracle`/`full_hits_sha256`；它从冻结 sizes/query ids
  与参数确定性重建公开 fixture blobs，用同一 raw Git blob oracle 独立重算
  每个 query 的完整 hits（含被公开投影省略的 `text`）、digest、counters 和
  outcome，再与报告逐字段对比；CLI 无 probe fallback 按 `full_search_json`
  的 `search(limit+1)` 页面语义重算并保留 `line`/`col`=null 口径。负控覆盖
  替换/重复 query 条目、篡改 hit line、同时改 content_read_bytes 与自报
  oracle expected 值。`parameters.sizes` 必须与报告 sizes 的唯一有序列表
  完全一致；`parse_sizes` 对输入顺序统一归一（如 `120,60` → `[60, 120]`），
  verifier 与参数入口口径一致；负控覆盖篡改 `parameters.sizes` 与删除
  size 条目。

## 实际 10k/100k 公开实跑（2026-12-25）

构建与运行命令（clean release binary，binary build-info 为
`commit=85401c079bacf82361c4d5d51829add8220a500b`、`dirty=false`、
`version=0.1.0`、`index_format=22`；`xref.exe` SHA-256
`29fe47f0c1b5474587146343e1dad501a379db7b131fde07582dc2d21ecb7d2f`，
`search_phase_probe.exe` SHA-256
`dc55118acd2bbb1b78a3469ef8fb153ca664dda4a5b651fc7bd62722f8a3166f`）：

```bash
cargo build --release --locked -p xref-cli
cargo build --release --locked -p xref-index --example search_phase_probe
python3 tools/bench-search-latency.py \
  --binary target/release/xref.exe \
  --probe target/release/examples/search_phase_probe.exe \
  --sizes 10000,100000 --repeats 3 --warmup 1 \
  --seed 166166 --non-ascii-ratio 0.25 \
  --out docs/data/search-latency-attribution-166.results.json
```

- 本次命令在本机 Windows 11 AMD64（16 logical CPU、约 31.4 GiB RAM、
  可用内存约 5.3 GiB、磁盘可用约 94.7 GiB）rc=0；资源预检通过。
  主机/环境为诊断记录，不是性能承诺。
- 规模：10,000 files（2,132,799 B，2,500 non-ASCII；index 27,587,267 B）
  与 100,000 files（21,287,799 B，25,000 non-ASCII；index 272,219,489 B），
  seed `166166`、ratio `0.25`、3 measured repeats + 1 warmup，全部 oracle/
  no-double-count/counters/identity 检查通过，attribution =
  `counters_support_environment_diagnostic_attribution`，
  `explains_164=false`。

**100k 实跑观测（in-process p50，warm，合成 tiny-file fixture，仅此环境）**：

| query | wall p50 | normal p50 | hits/state | cand / scan / read_files / read_bytes | 主要 phase |
|---|---:|---:|---|---|---|
| `short_full_scan` | 70.301 ms | 60.964 ms | 20, partial | 100000 / 101 / 101 / 25,401 | `candidate_order_ns` 70.154 ms |
| `high_frequency_limit` | 80.468 ms | 83.828 ms | 20, partial | 100000 / 21 / 21 / 5,301 | `candidate_order_ns` 77.743 ms |
| `path_filter` | 86.656 ms | 83.774 ms | 7, partial | 100000 / 8 / 8 / 2,046 | `candidate_order_ns` 82.448 ms |
| `per_file_cap` | 18.933 ms | 17.250 ms | 200, partial/cap | 25001 / 8335 / 8335 / 2,146,045 | `candidate_order_ns` 14.025 ms, `content_read_ns` 2.448 ms, `hit_collect_ns` 0.159 ms |
| `unique_case_insensitive` | 27.962 ms | 25.196 ms | 1, complete | 25000 / 25000 / 25000 / 6,367,399 | `candidate_order_ns` 13.804 ms, `content_read_ns` 6.989 ms, `candidate_filter_ns` 3.126 ms, `verify_match_ns` 1.255 ms |
| `absent_no_hit` | 30.391 ms | 27.037 ms | 0, complete | 25000 / 25000 / 25000 / 6,367,399 | `candidate_order_ns` 15.754 ms, `content_read_ns` 7.380 ms, `candidate_filter_ns` 3.307 ms |
| `unicode_kelvin_positive` | 31.476 ms | 26.839 ms | 1, complete | 25000 / 25000 / 25000 / 6,367,399 | `candidate_order_ns` 16.371 ms, `content_read_ns` 7.011 ms |
| `case_sensitive_no_hit` | 0.299 ms | 0.300 ms | 0, complete | 1 / 1 / 1 / 319 | `candidate_trigram_eval_ns` 0.293 ms, `non_ascii_superset_ns` 0 |
| `unicode_kelvin_case_sensitive_no_hit` | 0.360 ms | 0.366 ms | 0, complete | 1 / 1 / 1 / 298 | `candidate_trigram_eval_ns` 0.349 ms, `non_ascii_superset_ns` 0 |

10k 实跑同趋势但更小：full-scan/high-frequency/path_filter wall p50
4.214/3.991/4.306 ms 其中 `candidate_order_ns` 4.068/3.518/3.767 ms；
case-insensitive constrained（2500 non-ASCII candidates）wall p50 约
1.99–2.135 ms，`content_read_ns` 0.619–0.627 ms，`non_ascii_superset_ns`
仅 0.021–0.035 ms；case-sensitive constrained p50 约 0.037–0.043 ms 且
`non_ascii_superset_ns=0`。

**基于计数器的具体结论（仅该公开合成环境）**：100k 时，
(1) 全扫描/高频/path-filter 查询的主要耗时不是内容读取而是既有确定性
候选 id 排序 `candidate_order_ns`（占 phase sum 约 97%–99.8%，约
70–83 ms；full-scan 仅读 101 个文件因 limit 提前停止，high-freq 仅 21
个、path-filter 仅 8 个）；
(2) 大小写不敏感带非 ASCII 文件的 constrained 查询会把 25,000 个非 ASCII
候选并入（`unique_ci`/`absent`/Kelvin/literal 均为 `candidate_files=25000`,
`scanned_files=content_read_files=25000`, `content_read_bytes=6,367,399`），
主要成本是这 25k 候选的排序 ordering ~13.8–16.4 ms、逻辑内容读取
~6.99–7.38 ms、路径过滤 ~3.13–3.31 ms；`non_ascii_superset_ns` 本身仅
0.22–0.31 ms；
(3) case-sensitive 查询 `candidate_files=1`，`non_ascii_superset_ns=0`，
总 wall 0.299–0.360 ms，由 trigram 求值/编译主导；
(4) `per_file_cap` 中 `hit_collect_ns` 仅 0.159 ms，cap/partial 主要仍是
候选 ordering 与内容读取。
配对 normal-vs-instrumented wall ratio 在 10k/100k 多处于约 0.95–1.30
（受 warm 小查询计时噪声影响，且 phase sum 均 <= wall；例如 100k
`short_full_scan` phase_sum 70.286 ms <= wall 70.301 ms），只作 observer
overhead 证据，不作为通过阈值或延迟乘法修正。

## 限制与与 #164 的关系

- **环境诊断，不是 SLO**：单机 warm 缓存、无并发、单进程观察；不同主机/
  负载/冷缓存/大索引/文件大小分布不可直接比较；本次报告基于 clean release
  build（`commit=85401c0...`、`dirty=false`），binary 与 probe identity
  已如实记录在报告并独立校验。
- **fixture 性质**：公开合成小文件（10k 约 2.13 MB、100k 约 21.29 MB）、
  单文件高密度 cap 文件与固定 11 查询；不是真实代码库文件大小/语言/磁盘
  I/O 分布，也不覆盖冷页缓存/并发/HTTP/MCP/写路径。
- **不能解释 #164/私有/AOSP**：`#164` 是固定三仓 musl 私有/授权 artifact 上
  HTTP 并发读负载的公开聚合（`search_unique` p50 约 325 ms 级），语料规模、
  索引、读取方式与并发均与这里不同。本 harness 仅提供方向性方法参考和
  上述合成环境内部机制归因，`attribution.explains_164=false`，不把合成结果
  归因到 `#164`、私有环境或 AOSP 生产延迟。
- CLI fallback 仅用于无 probe 时保持 oracle/计数基础校验，明确
  `insufficient_to_attribute` 且无 phase/counter/paired-normal-wall 细分；
  probe 只有在 identity/args/oracle/计数/phase 无重复计时全部通过时报告
  `counters_support_environment_diagnostic_attribution`。
- 公开报告不含私有路径、fixture Git revision、原始 query 文本或源码
  snippet；所有私有扫描/查询/文件参数均不在仓库中。

## 测试/复现命令

```bash
# 仅快速测试/负控（XREF_BIN 指向已构建 xref；tiny 60/120 文件）
cargo test --locked -p xref-index --test search_phase_metrics
XREF_BIN=$PWD/target/release/xref python3 tools/test_bench_search_latency.py -v
# 无 probe CLI fallback 模式（13 tests；保持 content_read_*/phase 字段 null）
XREF_DISABLE_PHASE_PROBE=1 XREF_BIN=$PWD/target/release/xref python3 tools/test_bench_search_latency.py -q
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings

# 独立 probe 只读验证（不读 CURRENT、不生成 WAL/SHM）
python3 tools/bench-search-latency.py \
  --binary target/release/xref.exe \
  --probe target/release/examples/search_phase_probe.exe \
  --sizes 60,120 --repeats 3 --warmup 1 --out -
```
