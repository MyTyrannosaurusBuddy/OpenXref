# 全文搜索单次查询延迟归因（公开、可复现、opt-in，#166）

本文档说明 opt-in 的全文搜索单查询 phase 计时/计数诊断路径与公开合成
fixture harness。**不修改**默认生产 `search`/HTTP/CLI/索引语义、排序、
limit/cap 或资源预算；不修改既有归档（`#164`、`docs/data/*`）；不把诊断
结果包装成生产 SLO，也不声称能解释 `#164`、私有语料或 AOSP 规模结果。

## 公开入口

- Rust 库（opt-in，默认路径不调用）：
  `Searcher::search_with_phase_metrics(&self, q: &Query, limit: usize) -> Result<(SearchOutcome, SearchPhaseMetrics)>`
  （`crates/xref-index/src/search.rs`；`SearchPhaseMetrics` 从 crate 根 re-export）。
  默认 `search` / `search_with_deadline` / `search_with_checkpoint` 与 metrics
  变体走同一实现，除传入 `None` 指标外语义完全一致。
- Rust 独立探针（通过新增 opt-in `Searcher::open_generation_immutable`
  以 `mode=ro&immutable=1` 真正只读打开给定 index + 显式 snapshot，不读取/
  改写 `CURRENT`、不生成 `-wal`/`-shm`）：`crates/xref-index/examples/search_phase_probe.rs`。
- Python 公开可复现 harness：`tools/bench-search-latency.py`。
- Python 测试/负控：`tools/test_bench_search_latency.py`。
- Rust 集成测试：`crates/xref-index/tests/search_phase_metrics.rs`。

## 固定方法

1. **确定性公开合成 fixture**：固定 seed（默认 `166166`）与可控非 ASCII
   比例（默认 `0.25`，支持 `0..=1`）；非 ASCII 文件含中文注释与 Kelvin 符号
   (`U+212A`) 标记，ASCII 文件保持纯 ASCII。`--sizes` 默认 `10000,100000`
   （也支持显式更小规模，例如 `60,120`）。生成真实临时 Git 仓库并提交。
2. **真实索引**：通过干净环境执行 `xref index <repo> --out <index> --json`，
   记录 binary `build-info`（version/commit/dirty/index_format）、SHA-256、
   fixture 文件/字节/非 ASCII 数量/seed/resource 预检与索引文件/字节数。
   资源/磁盘不足或规模超出支持上限会返回 typed `insufficient_disk` /
   `insufficient_memory` / `insufficient_resources`，不会先创建大 fixture。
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
   （最小强制 3 次），报告 `p50`/`p95`/`max`/`min` wall ns 与全部 samples。
5. **in-process phase 采集**：若可发现 `search_phase_probe`（或 `--probe`
   / `XREF_PHASE_PROBE` 指定），在每个 fixture 上用只读
   `Searcher::open_generation` + `search_with_phase_metrics` 采集 8 个 phase
   ns 与语义计数。probe 不可用时 fallback 到 `xref search --json` 进程 wall
   （包含进程启动/加载，明确标记 `cli_process_wall` 与
   `phase_breakdown_unavailable`，报告 attribution 为
   `insufficient_to_attribute`；该 fallback 无 in-process phase/counter
   细分，hit 的 1-based `line`/byte `col` 为 `null`，但仍校验 byte 与
   UTF-16 `start_line`/`start_character`/`end_line`/`end_character`）。
6. **独立 raw Git blob oracle**：通过 `git ls-tree` + `git cat-file --batch`
   读取提交对象原始 blob（不读工作树），独立计算精确命中集合、顺序、每个
   hit 的 `start_byte`/`end_byte`、1-based `line`/byte `col`、0-based UTF-16
   `start_line`/`start_character`/`end_line`/`end_character`、snippet/highlight、
   `complete`/`truncated`/`next_offset`、cap/partial 语义。校验是**完整精确
   比较**（数量、顺序、每个坐标/字段、paging 状态），不是只检查前缀。
7. **公开报告 allowlist**：嵌套结构严格白名单校验；不含私有路径、fixture Git
   revision、原始 query 文本或源码 snippet；hit 只含合成相对路径与坐标。
   输出仅新建文件：`--out -` 默认 stdout；拒绝既有文件/目录/symlink（含
   dangling symlink）、symlink 祖先路径、Windows 保留设备名（`CON`/`NUL`/
   `AUX`/`PRN`/`COM1..9`/`LPT1..9` 及带后缀/尾随空格点形式）、缺失父目录；
   使用 `O_EXCL` 写入，绝不覆盖。

## 固定断言（Rust + Python 测试共同覆盖）

- **默认/metrics parity**：`search`、`search_with_deadline(None)`、
  `search_with_checkpoint(false)` 与 `search_with_phase_metrics` 的
  outcome/hits/flags 完全一致。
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
- **负控**：错误 query/no-hit 返回 0 hit；case-sensitive mismatch 0 hit；
  测试通过扭曲 query、交换/删除/篡改 hit、篡改 byte、篡改
  complete/truncated/next_offset、篡改 counters、以及 phase 总和超过 wall
  验证 oracle/不变量拒绝；窗口保留名/既有文件/dangling symlink 拒绝且不触碰
  原文件；资源/参数错误返回 typed blocker。

## Phase 边界与 no double-count 解释

`search_with_phase_metrics` 的 8 个 phase 是**顺序、互不重叠**的 elapsed
bucket，包住既有工作：

`compile_ns` → `candidate_plan_ns` → `candidate_order_ns`（含 path/neg
filter 编译、候选 id 组装与确定性排序）→ 每候选 `candidate_filter_ns` →
`content_read_ns` → `verify_match_ns` → `hit_collect_ns`（hit 收集/文件内排序）
→ `final_sort_ns`。checkpoint/deadline 判断与 observer 开销在 phase 之外，
因此 phase 之和通常略小于外层 wall；probe/harness 对每个 measured run 校验
`sum(phase_ns) <= wall_ns + 小容差`，任何重叠/重复计时会触发
`phase_counters_inconsistent`。计数是语义工作量不是时间；不要把它们相加为
延迟。

Repro：

```bash
# 构建 CLI 与 opt-in probe（probe 不在默认生产路径/HTTP/CLI 中）
cargo build --release --locked -p xref-cli
cargo build --release --locked -p xref-index --example search_phase_probe

# 仅快速测试/负控（XREF_BIN 必须指向已构建 xref；tests 仅跑 60/120 文件小规模）
XREF_BIN=$PWD/target/release/xref python3 tools/test_bench_search_latency.py -v
cargo test --locked -p xref-index --test search_phase_metrics

# 公开默认规模复跑（每次必须给新的输出路径；拒绝覆盖；stdout 用 -）
python3 tools/bench-search-latency.py \
  --binary target/release/xref --sizes 10000,100000 \
  --repeats 5 --warmup 1 \
  --probe target/release/examples/search_phase_probe \
  --out /tmp/search-latency-public.json
```

## 限制与与 #164 的关系

- **环境诊断，不是 SLO**：单机 warm 缓存、无并发、单进程观察；不同主机/
  负载/冷缓存/大索引不可直接比较。
- **不能解释 #164/私有/AOSP**：`#164` 是固定三仓 musl artifact 上 HTTP
  并发读负载的公开聚合（如 `search_unique` p50 约 325 ms 级），语料规模、
  索引、读取方式与并发均与这里不同。本 harness 只提供方向性方法参考
  （phase 计数可显示某类合成查询主要耗在候选规划/内容读取/验证哪一段），
  不能把合成结果归因到 `#164`、私有环境或 AOSP 生产延迟。
- 报告显式 `attribution.explains_164=false`；仅当 probe phase 计数完整、
  oracle/计数不变量全部通过且每 run 无重复计时时 attribution 才是
  `counters_support_environment_diagnostic_attribution`，否则明确
  `insufficient_to_attribute` 并给出 reasons（例如 probe 不可用的 CLI
  fallback 无 phase/counter 细分）。
- 默认 `10000,100000` 规模本次变更未在仓库归档实际运行结果；仓库测试只做
  60/120 文件公开合成 smoke 与负控。需要更大规模请在本地按上面命令用新输出
  路径复跑，不覆盖既有文件。
