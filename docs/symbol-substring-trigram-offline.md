# 符号名子串 UTF-8 三字节 gram 离线候选加速原型基线（#112）

本文件记录 #112 的**离线可复跑原型与测量**：在同一固定公开 XNU 只读快照上，
从只读快照生成独立 UTF-8 三字节 gram 候选索引，衡量能否用有界候选查询恢复
#111 中被 4,096 行预算漏掉的 Top-20 身份，以及旁路索引体积、构建耗时/峰值内存
与查询工作量/延迟分布。**本票不改正式 schema、索引格式、生产路径、API/Web 或
默认预算，不做生产上线，不宣称 AOSP 检全；#111 的 204 个预算外 Top-20 身份
只是比较基线。**

可复跑工具：

- 原型与测量 harness：`tools/bench-symbol-substring-trigram.py`
- 独立留出查询集（16 条）：`tools/symbol-substring-trigram-holdout-queries.json`
- 保留的 #111 36 条原始查询（成员/顺序不变）：`tools/symbol-substring-recall-queries.json`
- 负控/契约测试：`tools/test_bench_symbol_substring_trigram.py`
- 归档结构化结果：
  - `docs/data/symbol-substring-trigram-xnu-f6217f8.manifest.json`
  - `docs/data/symbol-substring-trigram-xnu-f6217f8.results.json`

## 固定快照与身份（与 #111 同一 XNU 索引）

- 语料：公开仓 `apple-oss-distributions/xnu` 固定 commit
  `f6217f891ac0bb64f3d375211650a4c1ff8ca1ea`（`xnu-12377.1.9`），干净
  checkout：5,698 tracked / 81,118,870 bytes / digest
  `2cff3857b1315618e4b3860e0875e4fba8901a452a943ecd55182c30189b472a`。
- 同一只读快照：#111 归档索引 generation `gen-1797987372992`，format 22，
  extractor 43，builder commit `1900462`（`dirty=false`），manifest SHA-256
  `90155df7006f586f6d5e50e0db57770d15c4cc06067cecb1a6519cb7bd2c33a0`，
  `index.sqlite` SHA-256
  `8e9577543e12641544a352acbaf7328ba14eb331ca0ff7e9531b5bcd41cbef3a`
  （909,811,712 bytes）；实际 **399,018 symbols**（files 5,683 / refs
  2,215,111）。
- 快照只读：oracle/索引构建用 Python `sqlite3` `mode=ro` + `query_only=ON`
  读取快照，旁路 sidecar 只写到 `--out/trigram-index.bin`；测量前后 `CURRENT`、
  `manifest.json`、`index.sqlite` SHA-256 完全一致
  （`snapshot_read_only_verified=true`）。
- #108 基线对照：在同一快照上用已验收的离线探针
  `symbol_substring_probe`（K=20，生产 4096 行预算不变）跑同一 52 条查询；
  36 条 #111 原始查询的 #108 outcome/entries/work 与归档
  `docs/data/symbol-substring-recall-xnu-f6217f8.results.json` 逐项一致
  （`archived_111_cross_check.all_match=true`，36/36，mismatches=[]）。
- 测试环境（仅记录，非 SLO）：计算云 `10.227.192.155`，Linux
  `5.4.0-148-generic` x86_64，AMD EPYC 7763 64-Core（cpu_count=256），
  RAM 528,179,952 KB，Python 3.8.10，起始 load average `[12.04, 11.97, 12.12]`，
  未 drop OS page cache，单进程离线 Python 原型。

## 固定查询集（保留 36 + 16 独立留出）

- 基线 36 条按 #111 **原成员、原顺序**保留
  （`tools/symbol-substring-recall-queries.json`，SHA-256
  `97900604147c24f26aa1c9ffb346602695626350cd4a90988499bff0d7a3c0a0`，
  harness 强制校验该 SHA 和 36 条数量）。
- 独立留出 16 条冻结于
  `tools/symbol-substring-trigram-holdout-queries.json`（SHA-256
  `a2deba44752cd518ba4bdd143cb87423cebe57bd558b9ae078dac44750b644eb`），
  `selection_rule.frozen_before_prototype_results=true`，仅按公开 XNU
  oracle/字面边界选定，不按原型结果删改用例，且与基线 36 条查询字面/ID 均
  不重复。覆盖：
  - 短于 3 UTF-8 字节的 `unsupported`：`ab`（oracle 有 6774 命中）、`é`
    （2 字节、oracle 0）、`_x`（oracle 839 命中）；明确不是“无结果”；
  - 3 字节 UTF-8 下边界：`中`（支持，oracle 0）；
  - 字面特殊字符：`operator+`（`+`，oracle 6）、`void*`（`*`）、`a_b`
    （`_`，oracle 145）、`a%b`（`%` 字面，oracle 0，不作通配符）；
  - NFC/NFD：`café`（5 字节）与 `cafe\u0301`（6 字节）字节序列保持不同；
  - 无命中/假候选：`abcde`（oracle 0，gram 成员交集负控：postings 4、
    gram membership checks 4、candidate 0；精确复核拒绝假候选由合成单测
    `abc_bcd_cde` 覆盖）、`holdout_absent_qzxv_trigram`（含缺失 gram，零
    postings/candidate）；
  - 稀疏/高频/晚首命中：`proc_lock`（10）、`task_create`（6，首命中第
    353115 行）、`error`（4089）、`result`（1726）。
- 合并顺序固定为 36 条原序 + 16 条留出顺序（共 52 条，顺序 SHA-256
  `239d17ad6a75996ddb2f27f203bcd3019c750887bcfe06f64bc465089d24fe3e`）；
  52 条结果全部归档。

## 离线候选原型与有界性

- **索引构建**：从只读快照读取全部 symbols 一次（index build 输入，不是查询
  执行），按 `(name UTF-8 字节, symbol_id)` 排序得到稳定 global ordinal；对每个
  名字字节生成所有重叠 3-byte gram（`windows(3)`），同一 symbol 内重复 gram 只
  写入 postings 一次；不足 3 字节的 symbol 有 **29,955** 个，不可能包含长度
  ≥3 字节的查询，因此不写入 postings（记录计数）。构建统计：
  - indexed symbols 369,063 / skipped short 29,955（共 399,018）；
  - raw trigram occurrences 3,729,285，同 symbol 重复删除 41,687；
  - distinct grams 32,723；postings entries 3,687,598；
  - postings length min 1 / max 12,570 / mean 112.69。
- **独立 sidecar**：原型专用二进制格式（magic `OXTRIG1` + 按 gram 排序 +
  varint posting count + delta-varint ordinal），只写到输出目录，不进入正式
  schema/索引格式；大小 **4,576,552 bytes**（11.47 bytes/symbol，为快照
  SQLite 909,811,712 bytes 的 **0.503%**），SHA-256
  `d53387a40d4f78294af4c41cb7abb7a18534268c107089e39cb84b36ec98ad27`。
- **构建耗时/内存**（Python 原型进程观测，非生产 Rust）：
  - snapshot 读取 1.2975 s；构建内存 postings index **1.8288 s**；序列化
    sidecar 0.6359 s；52 条查询合计 0.0039 s；
  - RSS：读取 symbols 后 356,852 KB → 构建 index 后 389,852 KB → 写 sidecar
    后 391,044 KB → 原型查询后/峰值 VmHWM **391,044 KB**（约 381.9 MiB）；
  - 说明：进程 RSS 包含 Python 解释器与一次性加载的 399,018 行 symbol 身份
    数据，index 自身增量约 33,000 KB；这是 Python 原型的观察上界，不代表
    生产 Rust 实现的内存承诺。
- **查询算法（有界，不先物化全量）**：
  1. 查询 UTF-8 字节长度 `<3` → 明确 `outcome="unsupported"`，零 postings/
     candidate 访问，不是 no-match；
  2. 对查询生成所有重叠 3-byte gram 并去重；查找各 gram postings list；任一
     gram 缺失 → `complete` 空 entries（零 candidate，数学上不可能有匹配）；
  3. 选最短 postings list 作为 driver，**逐条流式读取**，不从全量 symbol 表
     扫描、不物化全部 postings；其他查询 gram 用二分查找做成员校验；只有通过
     全部 gram 成员的候选才去读原名 bytes 做最终字面精确复核
     （`name_bytes.contains(query_bytes)`：区分大小写、不 trim、不折叠/归一化
     Unicode，`+ % _ *` 普通字符）；
  4. 结果按 global ordinal（name UTF-8 字节升序 + symbol_id 升序）输出，同名
     不同 ID 不合并；K=20，发现 K+1 个精确匹配即 `truncated`（不返回 K+1 项）；
     driver 读尽为 `complete`；
  5. 原型显式预算：`max_postings_entries_accessed=4096`、
     `max_candidate_rows_accessed=4096`；任一预算先触发且未截断/未读尽 →
     `outcome="partial"` + `partial_reason`（`postings_budget_exhausted` /
     `candidate_budget_exhausted`），是明确部分结果，不是 complete/no-match。
  6. 单独统计 `postings_entries_accessed`（driver postings 读取）、
     `gram_membership_checks`、`candidate_rows_accessed`（通过 gram 成员后
     做原名 exact 复核的行数）、`exact_matches_seen`、`entries_returned`；
     与命中数分开。
- **验证器**：独立离线全量 oracle（按 UTF-8 name 字节 + ID 排序、对原名做
  字节字面匹配）；`complete` 必须返回全部 oracle 匹配、`truncated` 必须返回
  K=20 且等于 oracle Top-K 且 `exact_matches_seen=K+1`；`partial` 必须带合法
  `partial_reason`、entries 为 oracle Top-K 前缀、预算计数达到对应上限；
  `unsupported` 必须零 entries/零访问且查询字节 <3；任何不一致都会使 harness
  非零退出。52 条基线/原型对拍全部一致（`all_baseline_validation_consistent=true`,
  `all_prototype_validation_consistent=true`）。

## 实测结果（52 条 = #111 36 条基线 + 16 条留出，K=20，原型预算 4096）

### 总体摘要

| 指标 | 全部 52 条 | #111 基线 36 条 | 留出 16 条 |
|---|---:|---:|---:|
| oracle Top-K 身份总数 | 471 | 348 | 123 |
| 其中 supported 查询 oracle Top-K | 371 | 288 | 83 |
| 其中 unsupported 查询 oracle Top-K | 100 | 60 | 40 |
| #108 基线恢复 Top-K | 154 | 144 | 10 |
| #108 基线恢复的 supported Top-K | 99 | 95 | 4 |
| #108 基线漏 Top-K（总） | 317 | 204 | 113 |
| **原型恢复 Top-K（总）** | **371** | **288** | **83** |
| **原型恢复 supported 查询 Top-K** | **371 / 371** | **288 / 288** | **83 / 83** |
| 原型漏 Top-K（总） | 100 | 60 | 40 |
| 原型 supported 漏 Top-K | **0** | **0** | **0** |
| 从 #108 基线漏召回中恢复的 Top-K | **272** | 193 | 79 |
| 完全恢复 oracle Top-K 的查询数（support 46 条） | **46 / 46** | 33/33 | 13/13 |
| 原型 outcome 计数 | complete 31 / truncated 15 / partial 0 / unsupported 6 | complete 21 / truncated 12 / unsupported 3 | complete 10 / truncated 3 / unsupported 3 |
| #108 基线 outcome 计数 | budget_exhausted 48 / truncated 4 | budget_exhausted 32 / truncated 4 | budget_exhausted 16 |
| #108 基线部分空结果（其中 oracle 有命中） | 35（24） | 21（17） | 14（7） |
| 原型部分空结果（其中 oracle 有命中） | **0（0）** | 0（0） | 0（0） |
| 原型 `partial` 数 | 0 | 0 | 0 |
| 原型 `unsupported` 数（其中 oracle 有命中） | 6（5） | 3（3） | 3（2） |

说明：

- **supported 查询全部恢复且逐项一致**：46 条 UTF-8 字节长度 ≥3 的支持查询中，
  原型 `complete`/`truncated` 全部按 oracle Top-K 逐项一致，恢复全部
  **371/371** 个 oracle Top-K 身份；其中 #108 基线只恢复了 99 个 supported
  Top-K，原型把基线漏掉的 **272 个 supported Top-K 身份全部恢复**（28 条
  查询有提升，含 #111 基线 21 条与留出 7 条）；#111 基线 21 条部分空（17 有
  命中）全部变为 complete/truncated；留出 14 条部分空（7 有命中）中 12 条变为
  complete/truncated、2 条短查询（`é`/`_x`）明确 unsupported，**原型部分空 0**。
- **unsupported 是明确第三类，不是无匹配**：6 条 unsupported 中 5 条 oracle
  实际有命中（`_t` oracle 24593、`_S` 9969、`_T` 5780、holdout `ab` 6774、
  `_x` 839；仅 `é` oracle 0）；它们合计持有 **100** 个 oracle Top-K 身份，
  全部不在原型返回中——这 100 个就是“原型漏 Top-K 总 100”的全部来源。
  #108 基线对短查询仍会按原预算返回部分结果（如 `_t` 9、`_S` 20、`_T` 20、
  `ab` 6、`_x` 0）；原型把 `<3` 字节明确标成 `unsupported`，不能把原型
  `unsupported` 统计成“无结果”或忽略其 oracle 命中。若产品不能接受短查询
  unsupported，需要另设计回退/保留 #108 路径或扩展候选方案，不能直接上线。
- **预算未在本样本触发**：prototype 最大 driver postings 访问为 652
  （`task_create`），最大 candidate rows 访问 21（K+1），均远低于 4096；
  因此实测 `partial` 数为 0。预算截断语义由合成负控单测验证（postings 3 行
  预算 / candidate 2 行预算均返回 `partial`，空 entries 的 partial 仍不是
  无匹配；不是只在文档声明）。
- **查询工作量/延迟分布**（单进程 Python 原型，仅观察，非生产/SLO）：

| 指标（52 条） | min | p50 | p95 | p99 | max | mean | sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| postings_entries_accessed | 0 | 21 | 527 | 652 | 652 | 64.62 | 3,360 |
| gram_membership_checks | 0 | 16 | 706 | 1,216 | 1,216 | 101.71 | 5,289 |
| candidate_rows_accessed | 0 | 1 | 21 | 21 | 21 | 7.46 | 388 |
| exact_matches_seen | 0 | 1 | 21 | 21 | 21 | 7.42 | 386 |
| entries_returned | 0 | 1 | 20 | 20 | 20 | 7.13 | 371 |
| distinct_query_trigrams | 0 | 4 | 23 | 26 | 26 | 7.15 | 372 |
| prototype elapsed_ms | 0.0016 | 0.0468 | 0.3147 | 0.5259 | 0.5259 | 0.0741 | 3.8543 |
| #108 baseline scanned_rows | 104 | 4096 | 4096 | 4096 | 4096 | 3798.56 | 197,525 |
| #108 baseline sqlite_vm_steps | 1046 | 40966 | 40966 | 40966 | 40966 | 37991.58 | 1,975,562 |
| #108 baseline elapsed_ms（probe） | 0.1124 | 3.3523 | 3.5649 | 8.2917 | 8.2917 | 3.2390 | 168.4301 |

注意：prototype 是 Python 内存 postings 原型；baseline 是 Rust 离线 probe 的
单次库调用计时；两者均非 warm-server/SLO 对比，仅记录观测。postings 访问与
candidate 访问单独统计，candidate 访问包含假候选复核（例如留出 `proc_lock`
postings 537 / candidate 11 / exact 10；`task_create` postings 652 / candidate
6 / exact 6），与命中数/entries 数分开。

### 留出 16 条逐条结果摘要

| id | query | prototype outcome | proto entries | oracle Top-K | proto recovered | baseline outcome | baseline entries | baseline recovered | postings | candidates | proto ms |
|---|---|---|---:|---:|---:|---|---:|---:|---:|---:|---:|
| holdout_short_ab | `ab` | unsupported | 0 | 20 | 0 | budget_exhausted | 6 | 6 | 0 | 0 | 0.0016 |
| holdout_short_e_acute | `é` | unsupported | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0.0017 |
| holdout_short_underscore_x | `_x` | unsupported | 0 | 20 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0.0017 |
| holdout_boundary_zhong | `中` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0.004 |
| holdout_literal_plus_operator | `operator+` | complete | 6 | 6 | 6 | budget_exhausted | 0 | 0 | 6 | 6 | 0.0416 |
| holdout_literal_star_void | `void*` | complete | 1 | 1 | 1 | budget_exhausted | 0 | 0 | 1 | 1 | 0.0112 |
| holdout_literal_underscore | `a_b` | truncated | 20 | 20 | 20 | budget_exhausted | 0 | 0 | 21 | 21 | 0.0526 |
| holdout_literal_percent_no_hit | `a%b` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0.0025 |
| holdout_nfc | `café` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0.0043 |
| holdout_nfd | `cafe\u0301` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0.0045 |
| holdout_false_candidate_abcde | `abcde` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 4 | 0 | 0.0098 |
| holdout_sparse_proc_lock | `proc_lock` | complete | 10 | 10 | 10 | budget_exhausted | 0 | 0 | 537 | 11 | 0.4067 |
| holdout_sparse_task_create | `task_create` | complete | 6 | 6 | 6 | budget_exhausted | 0 | 0 | 652 | 6 | 0.5259 |
| holdout_high_error | `error` | truncated | 20 | 20 | 20 | budget_exhausted | 4 | 4 | 58 | 21 | 0.0901 |
| holdout_high_result | `result` | truncated | 20 | 20 | 20 | budget_exhausted | 0 | 0 | 34 | 21 | 0.0997 |
| holdout_no_hit_absent_gram | `holdout_absent_qzxv_trigram` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0.0149 |

（36 条 #111 基线逐条结果仍在 `docs/data/symbol-substring-trigram-xnu-f6217f8.results.json`
的 `queries` 数组中，保留原 36 条顺序；例如 `high_thread` 从基线 6/20 恢复
到 20/20、`high_buf` 从 0/20 到 20/20、`lex_late_9999pct` 从 0/2 到 2/2、
`medium_syscall` 从 0/20 到 20/20；3 条短查询 `_t`/`_S`/`_T` 为 unsupported。）

## 负控与测试

`python3 tools/test_bench_symbol_substring_trigram.py -v` → **10 passed**：

- `test_baseline_36_is_unchanged_and_holdout_has_required_independent_queries`：
  验证 #111 36 条 SHA/数量/顺序未变、留出 16 条成员不重复、必需 tag、NFC/NFD
  字节不同、短查询/3 字节边界存在。
- `test_build_index_dedupes_repeated_and_overlapping_grams`：重叠 gram、同名内
  重复 gram 去重、raw/postings/duplicate 计数与查询 exact 顺序。
- `test_same_name_distinct_ids_keep_order_and_are_not_merged`：同名不同 ID
  保留全部身份、按 `(name bytes, id)` 稳定排序、不合并。
- `test_false_candidates_are_exact_rechecked`：`abc_bcd_cde` 含全部单 gram 但
  不含连续 `abcde`，exact 复核拒绝假候选。
- `test_literal_unicode_nfc_nfd_and_plus_percent_underscore_star`：NFC/NFD 区分、
  `+`/`%`/`_`/`*` 字面、`%` 不当通配符。
- `test_k_plus_1_boundary_and_no_merge`：20 命中 complete、21 命中 truncated
  且只返回前 20。
- `test_unsupported_short_queries_are_distinct_from_no_match`：1/2 字节与 2 字节
  UTF-8 `é` 为 unsupported 且零访问；3 字节 UTF-8 `中` 支持；缺失 gram 为
  complete 空且零 candidate。
- `test_postings_and_candidate_budgets_return_explicit_partial_never_empty_no_match`：
  小预算下 postings partial 与 candidate partial（假候选先耗尽候选预算、真实
  命中在预算外导致空 entries partial）均明确 `partial`，验证器拒绝伪装 complete。
- `test_validator_negative_controls_are_structured_and_can_fail`：错终态、少
  返回、乱序、合并身份、错误 partial reason/预算计数/前缀、short 伪报 complete、
  long 伪报 unsupported、超预算/work 计数错均实际失败且返回结构化字符串 issues。
- `test_sidecar_serialization_is_deterministic_and_measured`：sidecar magic、
  字节数/hash 确定性、输入顺序无关。

CI package job 已加入 `python3 tools/test_bench_symbol_substring_trigram.py -v`。

## 一键复跑

前置：固定 commit XNU clean checkout；固定 XNU 只读索引（与 #111 归档同
generation 的 index 目录，或按 #111 文档用 `xref index` 从固定 commit 构建）；
当前 commit 构建的 #108 离线探针（`cargo build --release --locked -p xref-index
--example symbol_substring_probe`）。测试脚本与 `bench-symbol-substring-recall.py`
放在一起（默认查询路径相对脚本目录）。

```bash
git clone https://github.com/apple-oss-distributions/xnu.git ~/decompile/xnu
git -C ~/decompile/xnu checkout --detach f6217f891ac0bb64f3d375211650a4c1ff8ca1ea

# 构建 #108 基线探针（如果已有可省略）
cargo build --release --locked -p xref-index --example symbol_substring_probe

python3 tools/bench-symbol-substring-trigram.py \
  --corpus ~/decompile/xnu \
  --index /path/to/fixed-xnu-index \
  --probe target/release/examples/symbol_substring_probe \
  --baseline-queries tools/symbol-substring-recall-queries.json \
  --holdout-queries tools/symbol-substring-trigram-holdout-queries.json \
  --recall-results docs/data/symbol-substring-recall-xnu-f6217f8.results.json \
  --out /tmp/symbol-substring-trigram
```

本次实际在计算云执行命令（使用归档同一 XNU 索引与 probe binary）：

```bash
python3 ~/openxref-bench/bench-symbol-substring-trigram.py \
  --corpus ~/decompile/xnu \
  --index ~/openxref-bench/symbol-substring-recall-111-final2/index \
  --probe ~/openxref/bin/symbol_substring_probe-111-final \
  --baseline-queries ~/openxref-bench/symbol-substring-recall-queries.json \
  --holdout-queries ~/openxref-bench/symbol-substring-trigram-holdout-queries.json \
  --recall-results ~/openxref-bench/symbol-substring-recall-xnu-f6217f8.results.json \
  --out ~/openxref-bench/symbol-substring-trigram-111-final
# exit 0; status=success; 52/52 baseline+prototype validation consistent; archived #111 36/36 match
```

（脚本实际参数为 `--corpus/--index/--probe/--baseline-queries/--holdout-queries/
--recall-results/--out`；`--recall-results` 可省略，省略时不做 #111 归档 36 条
交叉核对但仍会用 probe 计算 52 条 #108 基线。）

## 结论与边界（仅据本测量）

1. **收益**：在固定 XNU 399,018 symbols 快照、同 #111 36 条 + 16 条留出查询
   上，UTF-8 3-byte gram 候选原型对 46 条 supported 查询恢复 **371/371** 个
   oracle Top-K 身份（#108 基线仅恢复其中 99 个），恢复 #108 基线漏掉的
   **272 个** supported Top-K 身份；#111 基线 22 条曾漏 Top-K（其中 21 条
   在 supported 范围内全部恢复，剩 1 条短查询 `_t` 明确 unsupported）及
   21 条部分空（17 有命中）在 supported 范围内全部消除；原型 sidecar 4.58MB
   （约 0.5% 快照 SQLite）、Python 构建 1.83 s、查询 p50 0.047 ms / p95
   0.315 ms（与基线 probe p50 3.35 ms 仅作观察，非生产对比）。
2. **条件/不划算或需单独评估的点**：
   - **短于 3 字节查询**（36 条基线中的 `_t`/`_S`/`_T` 与留出 `ab`/`é`/`_x`，
     共 6 条）原型明确 `unsupported`，它们持有 100 个 oracle Top-K 身份
     （其中 5 条 oracle 有命中）；若产品要求短查询保持现有 #108 行为，必须保留
     回退路径或设计其他索引策略，不能直接把 unsupported 当无结果上线；
   - Python 原型 RSS 391MB/构建 1.83s 包含解释器与完整 symbol 行，不代表生产
     Rust 内存/耗时；要上线必须另立生产设计票评估 Rust sidecar 内存布局、
     增量/重建维护成本、与现有 schema/预算/API/Web 契约的取舍；
   - 本样本所有 supported 查询 driver postings 最大 652、candidate 最大 21，
     未触发 4096 原型预算，因此实测 `partial`=0；超预算 partial 仅在合成负控
     单测中验证；不能据此宣称任意查询/大库都不会触发 partial。
3. **结论**：数据支持“单独评估候选加速索引”的方向（对 ≥3 字节查询收益明确），
   但**本票不扩到生产**：不改正式 schema/索引格式/运行时/API/Web/默认预算，
   不宣称 AOSP 检全或 SLO；短查询 unsupported 语义与生产 Rust sidecar 成本是
   是否继续的前置决策条件。

## 限制

- 单一固定 XNU L1 heuristic 快照；52 条固定查询（36+16）不是随机总体估计，
  不外推 AOSP/其他仓库。
- Python 离线原型；构建耗时、查询耗时、RSS 是单进程观察值（无 cache drop、
  无 SLO 阈值），包含 Python 解释器与一次性加载的 symbol 行，不代表生产实现。
- sidecar 是原型专用二进制编码，不是生产索引格式；查询不改/不写快照。
- `<3` 字节查询明确 unsupported，不作为 no-match；`partial` 独立于 no-match；
  本样本未触发 partial，只有合成负控覆盖。
- 未做并发/多进程/热更新/增量重建/压缩调参/内存上限或 AOSP 规模测试。
