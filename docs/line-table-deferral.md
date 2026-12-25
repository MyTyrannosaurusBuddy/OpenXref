# 全文搜索行表延后至命中收集（公开、可复现、#175）

本文档说明 #175 对全文搜索命中路径的最小改动、工作量计数与阶段口径、
公开测试/负控，以及真实 Git A/B/C 与 10k/100k 合成 Git 的公开 benchmark
方法。**不修改**索引格式（仍为 22）、HTTP/CLI JSON schema、查询解析、
正则/UTF-8 解码/线程模型、per-file/global limit/cap 或 deadline 语义；
不改写 line semantics/缓存/pack 结构；不修改既有 `#164/#166/#168/#169/#171`
归档、冻结报告或旧 harness。旧快照仍可读，`CURRENT` 不改。

本次新增：
- 代码：`crates/xref-index/src/search.rs`（行表构造延后 + opt-in 计数）。
- 新增 opt-in 探针：`crates/xref-index/examples/line_table_probe.rs`
  （schema `openxref-line-table-probe-v1`；既有 `search_phase_probe` v2
  保持原样，不改 schema）。
- 测试：`crates/xref-index/tests/line_table_deferral.rs` 与
  `crates/xref-index/src/search.rs` 单测。
- 公开 harness 与负控：`tools/bench-line-table-deferral.py`、
  `tools/test_bench_line_table_deferral.py`。
- 公开报告归档：`docs/data/line-table-deferral-175.results.json`
  （schema `openxref-line-table-deferral-175-v1`，SHA-256
  `cd5be5f1fe238636e5fd1f08a9bbe65e67988313f73216730234c1686746e01f`）。

## 最小实现与语义保持

`Searcher::search_with_checkpoint_metrics` 原实现（`search.rs`）在候选文件
读出内容 bytes 后、验证完整 query 和全局 limit probe **之前**无条件执行
`line_starts(bytes)`，对 no-hit 文件以及达到全局 limit 后仅用于区分
“恰好 limit / 仍有命中被截断”的 lookahead 候选都扫描并分配行表。

#175 将 `line_starts(bytes)` 唯一调用点移到完整 query 验证通过、确实进入
命中收集的路径内（`files_matched.insert(id)` 之前、`collect_start` 计时内）：

- 候选顺序、路径/语言/否定过滤、content lookup、完整 AND/regex 验证、
  per-file cap（500）、全局 limit K/K+1 探针、truncated/complete/degraded、
  deadline/checkpoint 位置与错误类型、返回字段全部保持原样。
- no-hit 文件与达到 limit 后的所有 lookahead 候选构造 **0** 个行表；
  实际进入命中收集的每个文件最多构造 1 次（即使单文件贡献多条命中/多个
  pattern 命中）。
- 已验证的 byte/UTF-16/highlight/1-based line/byte col、CRLF、裸 CR、
  CJK、emoji、多行 regex、隐式 AND 等行为不变；没有新增解析行为或
  line semantic 改动。
- `line_starts` 的原始字节扫描逻辑与输出未变，仅调用时机改变。

### 阶段计时口径（保留 #166 兼容）

`SearchPhaseMetrics` 的 9 个 phase 字段与顺序不变。移动后：

- `content_read_ns` 不再包含 `line_starts` 行表构造；
- `hit_collect_ns` 现在包含每文件至多一次的行表构造；
- `phase_sum` 仍覆盖同一批工作量，顺序互不重叠，`sum(phases) <= wall`
  的 #166/no-double-count 校验不变；
- 与旧版对比时 `content_read_ns` 降低、`hit_collect_ns` 升高是**阶段转移**
  的如实记录，不将阶段转移误报为总 wall 提升；是否整体收益按总 wall 描述性
  数据如实报告，不强制毫秒收益承诺。

## 工作量计数（实测实际调用，normal 路径无额外开销）

- `SearchPhaseMetrics` 新增 opt-in 字段 `line_table_builds: usize`：仅在
  `search_with_phase_metrics`（传入 `Some(metrics)`）路径中，在实际
  `line_starts(bytes)` 调用点旁自增；默认 `search` / `search_with_deadline` /
  `search_with_checkpoint` 传 `metrics=None`，没有 atomic/thread-local/
  callback 等 normal 路径开销。
- 既有 `openxref-search-phase-probe-v2` 的 JSON schema/字段不变（不新增
  字段，冻结 #166 归档仍按旧 schema 可校验）。
- 新探针 `line_table_probe`（`openxref-line-table-probe-v1`）在每次 run 和
  top-level 输出 `line_table_work.line_table_builds`（实际 opt-in 计数），
  同时保留与 #166 同名的 10 个 counts、9 个 phase 字段、normal/instrumented
  配对 wall、hits digest，并只读 immutable 打开 pinned generation，不读/写
  `CURRENT`、不建 WAL/SHM sidecar。
- 成功结果的不变量：`line_table_builds == files_matched`（进入收集的已验证
  文件数）；no-hit 为 0；limit 后 lookahead probe 不增加计数。
- **原版无条件调用负控**：
  - Rust 单测在 `line_starts` 内用 `#[cfg(test)]` thread-local hook 计数
    真实调用次数，对同一 fixture 比较 deferred 计数与原版无条件放置
    （每内容读取候选立即构造）计数：例如 no-hit 3 个候选 deferred=0、
    legacy=3；limit 后 miss probe deferred=1、legacy=3；匹配 lookahead
    deferred=1、legacy=2；dense 单文件多命中 deferred=1。该 hook 仅在
    `cfg(test)` 编译，不进入 release 正常路径。
  - 公开报告中 baseline 旧 #166 探针 schema v2 没有行表计数字段；旧代码
    保证每个 `content_read_files` 精确构造一次行表，因此 baseline 的
    `line_table_work.line_table_builds` 明确标记
    `source=legacy_unconditional_equals_content_read_files`（由 baseline
    实测 `content_read_files` 得出，不是从 candidate 侧伪造）；candidate
    的 `line_table_builds` 标记 `source=actual_opt_in_line_table_builds`。
    harness 还要求存在 baseline legacy>0 且 candidate=0 的 no-hit 证据及
    legacy>candidate 的 limit/收集证据，并独立校验 candidate 计数等于 oracle
    期望的唯一收集文件数。

## 公开测试与负控

### Rust 测试

- `crates/xref-index/src/search.rs` 单测
  `line_table_builds_are_deferred_and_count_actual_calls`：用 cfg(test) hook
  测实际调用，覆盖 no-hit=0、limit 后多 miss、limit 后 lookahead 命中、
  单文件多命中最多 1 次、normal/metrics 一致性，以及原版无条件放置负控。
- `crates/xref-index/tests/line_table_deferral.rs`：真实临时 Git 仓库两个
  已提交代 A/B，随后保留 dirty 修改与未跟踪 future-C；通过
  `git ls-tree -r -z` + `git cat-file --batch` 读取提交原始 blob 构造独立
  oracle（不读工作树），逐字段校验 `SearchOutcome`、顺序、snippet、
  highlight、byte/UTF-16 坐标、counters、`line_table_builds`：
  - ASCII、CJK、emoji、CRLF、裸 CR、多行 regex、隐式 AND、短查询 full-scan；
  - 密集命中、稀疏、no-hit、大小写敏感/不敏感、Kelvin 正/负控；
  - limit K/K+1（`total-1/total/total+1`）、达到 limit 后多 miss、达到
    limit 后进一步命中标记 truncated 且不构造行表；
  - per-file 510 命中 cap→500、include/exclude/lang/组合过滤；
  - dirty/future-C 不可见、旧代 A 在 B 构建后仍可读、`CURRENT` 不变；
  - 纯错 pin/路径逃逸失败且不回退 CURRENT、deadline/checkpoint 报错后可恢复
    且后续 metrics/outcome 精确匹配 oracle。
  - normal / `search_with_deadline(None)` / `search_with_checkpoint(false)` /
    `search_with_phase_metrics` 的 outcome 完全一致。

### Python harness 与负控

- `tools/bench-line-table-deferral.py`：
  - **真实 Git A/B/C**：固定公开 fixture 写两代提交 A/B，用 candidate
    `xref index` 在同一 index 构建两代并校验旧代 manifest 仍在，随后在
    worktree 留下 dirty 修改与未跟踪 future-C。通过原始 Git blob 独立
    oracle 校验 baseline/candidate 两个 probe 的 normal+metrics 精确完整
    有序 outcome、坐标、counters、行表计数与 parity；校验 dirty/future-C
    不可见、旧代可读、`CURRENT` 与 index tree 指纹探针前后不变，以及
    baseline/candidate probe 对错误 pin 均失败不产出报告。查询覆盖上述
    ASCII/CJK/emoji/CRLF/裸 CR/多行 regex/AND/短词/密集/稀疏/no-hit/
    limit K±1/limit 后多 miss/cap/过滤/混合大小写/Kelvin 等。
  - **合成 10k/100k Git**：复用 #166/#168 公开 fixture 方法（seed 166166、
    non-ASCII ratio 0.25、真实 Git fast-import、raw blob oracle 独立校验）。
    查询集为 #166 冻结 11 条 + #175 新增 3 条：no-hit/非 ASCII superset
    no-hit、达到 limit 后多 miss（`unique_limit_one_many_miss`）、达到 limit
    后进一步命中（`short_full_scan_limit_one`）、命中收集且尾部多 miss
    （`per_file_cap_collect_tail_misses`, limit=600 跨过 500 cap 继续扫描尾
    部）。同一 host 每个 query 每个 repeat 交替 baseline→candidate /
    candidate→baseline 调用 probe（AB/BA 交错），报告记录 normal 与
    instrumented wall 的 p50/p95、phase、counters、baseline legacy 与
    candidate 实测 line-table builds。
  - **输出保护与报告 allowlist**：`--out` 仅允许 tree-external 新文件
    （拒绝工作树 protected root、临时 work tree、既有文件/目录、leaf 与
    ancestor symlink（含 dangling）、Windows 保留设备名/后缀、缺失父目录），
    使用 `O_EXCL` 写入，不覆盖；`--out -` 输出到 stdout。公开报告逐层严格
    allowlist，仅含公开固定 query id/category、counters/outcome、binary/
    probe/tool SHA-256 identity、公开 synthetic manifest digest 与描述性
    latency/work 字段；不含原始 query 文本、源码/snippet、host/temp 路径、
    fixture Git commit、snapshot pin、hit path/坐标、hit digest；内置
    forbidden-marker redaction 自检。报告 validator 从参数独立重算合成
    fixture/manifest/blob oracle 与固定真实 Git fixture 的 raw blob oracle，
    再逐字段校验报告（counters/outcomes/line-table counts/phase/wall 聚合
    一致性等）。
- `tools/test_bench_line_table_deferral.py`：负控覆盖输出保护（既有/
  symlink/dangling/reserved/protected/CLI 退出码）、probe identity/args/
  schema/runs/counts/outcome/phase/line_table_work 篡改拒绝、真实 Git oracle
  坐标/文本语义（CRLF、裸 CR、emoji UTF-16、CJK、多行 regex、AND、cap、
  dirty marker），以及报告 validator 的独立 oracle 重算与逐字段篡改拒绝、
  forbidden-marker 拒绝、原始 query/路径/digest 不出现在报告。

## 命令

```bash
# Rust targeted tests
cargo test --locked -p xref-index --lib line_table_builds_are_deferred_and_count_actual_calls
cargo test --locked -p xref-index --test line_table_deferral

# Python harness tests / negative controls
python3 tools/test_bench_line_table_deferral.py -v

# Full public benchmark (clean baseline/candidate binaries and probes;
# --out must be a new tree-external file; archive later via a separate commit)
cargo build --release --locked -p xref-cli
cargo build --release --locked -p xref-index --example search_phase_probe
cargo build --release --locked -p xref-index --example line_table_probe
python3 tools/bench-line-table-deferral.py \
  --baseline-binary <baseline-src>/target/release/xref.exe \
  --baseline-probe <baseline-src>/target/release/examples/search_phase_probe.exe \
  --binary <candidate-src>/target/release/xref.exe \
  --probe <candidate-src>/target/release/examples/line_table_probe.exe \
  --sizes 10000,100000 --repeats 3 --warmup 1 \
  --seed 166166 --non-ascii-ratio 0.25 \
  --out <new-tree-external-line-table-report.json>
```

baseline 必须是干净 `06b763c550966cf1268c1a7f482df58d918173a9` 构建
（`dirty=false`，`search_phase_probe` v2）；candidate 必须是干净精确提交
构建（`dirty=false`，`commit != baseline`，`line_table_probe` v1），两者
`index_format` 一致；报告记录 exact binary/probe/tool SHA-256 与 build-info。
probe 只读 immutable 打开显式 pinned generation，不改 `CURRENT`。

## 实跑结果（2026-12-26，clean exact baseline/candidate，WSL Linux musl release）

- **实测命令**（从仓库根目录、输出树外新文件；stdout/stderr 为空且 rc=0）：

```bash
python3 tools/bench-line-table-deferral.py \
  --baseline-binary /tmp/openxref-175-build/bin/xref-baseline-06b763c \
  --baseline-probe /tmp/openxref-175-build/bin/search_phase_probe-baseline-06b763c \
  --binary /tmp/openxref-175-build/bin/xref-candidate-c00a5b5 \
  --probe /tmp/openxref-175-build/bin/line_table_probe-candidate-c00a5b5 \
  --sizes 10000,100000 --repeats 3 --warmup 1 --seed 166166 --non-ascii-ratio 0.25 \
  --out /tmp/openxref-175-build/results-175.json
```

- **身份（全部 `build-info dirty=false, index_format=22, version=0.1.0`）**：
  - baseline commit `06b763c550966cf1268c1a7f482df58d918173a9`；`xref` SHA-256
    `9c2b3b8853863d90149beef2f97f12f5977b0b0637fb157efef1d1dd29f2d421`；
    `search_phase_probe` v2 SHA-256
    `2eacf4d85d377f651a0ff3de99cb407364c9320371deac3594c67e9216a894f2`。
  - candidate commit `c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3`；`xref` SHA-256
    `7c21df94759a021d8c096ee032f3783f1c8cd13aa067d545a0b655ba78f25e67`；
    `line_table_probe` v1 SHA-256
    `db135e3a95abb7416aefdd9016ec2eec6b6cf0267546331a6f8aea87e58239f2`。
  - 报告 SHA-256
    `cd5be5f1fe238636e5fd1f08a9bbe65e67988313f73216730234c1686746e01f`；
    `validate_public_report` 重算通过；离线复核命令
    `python3 tools/bench-line-table-deferral.py --verify-report
    docs/data/line-table-deferral-175.results.json` → `ok=true, sizes=[10000,100000],
    queries=28, real_git_queries=32`。**归档 verifier 绑定**：历史工具
    digest `a77f2bfe…` 仅接受精确原归档字节 SHA `cd5be5f1…`（含原始
    baseline/candidate binary/probe 固定 SHA 与 candidate commit
    `c00a5b5…`），任意等价格式改写/字段篡改均拒绝；当前脚本 digest 可用
    可重用验证器并支持 `--expect-candidate-commit` /
    `--expect-candidate-binary-sha256` / `--expect-candidate-probe-sha256`
    独立绑定实际身份；所有 comparison 的 p50/p95 ratio、delta、builds 与
    note 均从两侧实际统计统一重算并逐项相等校验（baseline 为 0 时 ratio
    必须为 null），不接受夸大倍率；`controls` 全部 true（
    `raw_git_oracle_passed`, `exact_baseline_candidate_parity`,
    `phase_no_double_count`, `line_table_work_verified`,
    `legacy_unconditional_negative_control_verified`,
    `interleaved_ab_order`, `real_git_ab_checks`, `redaction_self_check_ok`）。
    `real_git` 32 条查询（A/B+C dirty）全部与 raw Git oracle/两边 parity 通过，
    old generation readable、CURRENT/index tree unchanged、dirty C invisible、
    wrong pin rejected。
- **10k/100k 实测代表数据**（`line_table_builds` baseline legacy → candidate
  actual；counters/candidate/scanned/read 来自 candidate 实际 probe；时延单位
  ms，p50 / p95，normal / metrics；完整 14 条查询 ×2 size 的 p50/p95、9 phase、
  counters 与 drains 均在归档 JSON）：

| size | query class | builds base→cand | cand files (candidate/scanned/read) | cand read bytes | cand norm p50/p95 | cand metric p50/p95 | base norm p50/p95 | base metric p50/p95 |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 10k | `absent_no_hit` | 2500→0 | 2500/2500/2500 | 631,399 | 0.708/0.829 | 0.942/1.062 | 1.197/2.606 | 1.348/1.893 |
| 10k | `unique_limit_one_many_miss` | 2500→1 | 2500/2500/2500 | 631,399 | 0.810/1.204 | 0.994/1.426 | 1.192/1.194 | 1.497/1.945 |
| 10k | `per_file_cap_collect_tail_misses` | 2501→1 | 2501/2501/2501 | 651,990 | 0.940/1.029 | 1.220/1.466 | 1.508/1.685 | 1.768/2.123 |
| 10k | `unique_case_insensitive` | 2500→1 | 2500/2500/2500 | 631,399 | 0.782/1.292 | 1.005/1.478 | 1.249/1.528 | 1.515/2.190 |
| 10k | `high_frequency_limit` | 21→20 | 10000/21/21 | 5,301 | 1.290/1.428 | 1.282/1.302 | 1.265/1.334 | 1.274/1.319 |
| 100k | `absent_no_hit` | 25000→0 | 25000/25000/25000 | 6,367,399 | 7.824/10.234 | 11.318/12.669 | 13.450/15.266 | 15.818/19.041 |
| 100k | `unique_limit_one_many_miss` | 25000→1 | 25000/25000/25000 | 6,367,399 | 9.918/11.908 | 11.703/13.195 | 13.824/15.024 | 15.683/17.210 |
| 100k | `per_file_cap_collect_tail_misses` | 25001→1 | 25001/25001/25001 | 6,387,991 | 8.847/9.554 | 11.299/11.752 | 14.719/14.972 | 17.199/20.011 |
| 100k | `unique_case_insensitive` | 25000→1 | 25000/25000/25000 | 6,367,399 | 9.903/12.051 | 13.634/14.292 | 15.619/15.915 | 17.894/18.159 |
| 100k | `high_frequency_limit` | 21→20 | 100000/21/21 | 5,301 | 7.709/7.900 | 7.131/8.081 | 7.598/8.201 | 7.184/8.635 |

- **工作量消除结果（必要验收）**：no-hit `absent_no_hit` 10k/100k 从
  2500/25000 → **0**；`unique_limit_one_many_miss` 2500/25000 → **1**；
  `per_file_cap_collect_tail_misses` 2501/25001 → **1**；no-hit case-sensitive/
  Kelvin 等 builds=0；每个实际进入 collect 的文件最多 1 次；单文件多命中
  `unique_case_insensitive` 2500/25000 → 1；baseline legacy 计数为旧
  unconditional 等于 `content_read_files` 并由 Rust 真实 hook 负控验证。
- **时延解释（诚实说明）**：多数 no-hit/稀疏/收集类查询 wall 有不同程度下降
  （例如 100k absent_no_hit normal p50 13.450→7.824ms、per_file_cap_tail
  14.719→8.847ms），但并非所有查询都有收益，`high_frequency_limit` 等
  10k/100k 基本持平或 p50 略有波动（候选 1.290 vs 1.265 / 7.709 vs 7.598ms），
  说明不能把阶段转移（content_read_ns→hit_collect_ns）或个别类收益当作整体
  毫秒收益/SLO；延迟数据仅同机 warm 描述性证据，不是跨机承诺。
  计划保留所有冻结旧档未改；`content_read_bytes` 是逻辑 mmap 字节不是物理 I/O。
- **必要验收边界**：实际 `line_table_builds` 消除可重复验证；baseline
  legacy unconditional 计数与负控可重复验证；如某些查询/整体 wall 无明显
  收益或存在噪声，如实说明，不以阶段转移或计数消除冒充整体毫秒收益。
- 延迟 p50/p95 只作同机、warm、单进程、公开合成/小型真实 Git fixture 的
  描述性证据，不是 SLO、不解释私有 Android17/AOSP 或 #164 musl 并发负载；
  若某些查询或整体 wall 无明显收益/存在噪声，如实说明，不以阶段转移或
  计数消除冒充整体毫秒收益。
- 限制：warm in-process、无并发/冷缓存；`content_read_bytes` 是 mmap 逻辑
  捕获字节不是物理磁盘 I/O；phase 顺序 bucket 之和可能小于外层 wall；
  baseline 旧 probe schema v2 不含 `line_table_builds` 字段，仅报告由旧
  unconditional 代码不变式得出的 legacy 计数并明确标记来源。
