# 符号名子串 UTF-8 三字节 gram 离线候选加速原型基线（#112）

本文件记录 #112 的**离线可复跑原型与测量**：在同一固定公开 XNU 只读快照上，
从只读快照生成独立 UTF-8 三字节 gram 候选索引，衡量能否用有界候选查询恢复
#111 中被 4,096 行预算漏掉的 Top-20 身份，以及旁路索引体积、构建耗时/峰值内存
与查询工作量/延迟分布。**本票不改正式 schema、索引格式、生产路径、API/Web 或
默认预算，不做生产上线，不宣称 AOSP 检全；#111 的 204 个预算外 Top-20 身份
只是比较基线。**

本版按独立复审意见修正了有界计量：原型的 `postings` 预算现在统计**每一次
postings 元素读取**（driver 顺序读取 + 二分探测 + 最终相等确认），不再只统计
driver 读取；并新增 10k/100k 稠密假候选和总读预算边界的正负控，对冻结的 52 条
查询重跑并更新结果。未改查询集，未动生产代码。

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
  RAM 528,179,952 KB，Python 3.8.10，起始 load average `[12.37, 12.57, 12.69]`，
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
  - 无命中/假候选：`abcde`（oracle 0，gram 成员交集负控：driver postings 4、
    total postings reads 22、gram membership probes 15、equality reads 3、
    candidate 0；精确复核拒绝假候选由合成单测 `abc_bcd_cde` 覆盖）、
    `holdout_absent_qzxv_trigram`（含缺失 gram，零 postings/candidate）；
  - 稀疏/高频/晚首命中：`proc_lock`（10）、`task_create`（6，首命中第
    353115 行）、`error`（4089）、`result`（1726）。
- 合并顺序固定为 36 条原序 + 16 条留出顺序（共 52 条，顺序 SHA-256
  `239d17ad6a75996ddb2f27f203bcd3019c750887bcfe06f64bc465089d24fe3e`）；
  52 条结果全部归档。本次复审修正后没有增删或替换任何查询。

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
  - snapshot 读取 1.0831 s；构建内存 postings index **1.7548 s**；序列化
    sidecar 0.6422 s；52 条查询合计 0.0089 s；#108 probe 0.2237 s；离线
    oracle/验证 9.9759 s；总墙钟 16.2047 s；
  - RSS：读取 symbols 后 357,008 KB → 构建 index 后 389,688 KB → 写 sidecar
    后 390,660 KB → 原型查询后/峰值 VmHWM **390,848 KB**（约 381.7 MiB）；
  - 说明：进程 RSS 包含 Python 解释器与一次性加载的 399,018 行 symbol 身份
    数据，index 自身增量约 32,680 KB；这是 Python 原型的观察上界，不代表
    生产 Rust 实现的内存承诺。
- **查询算法（有界，不先物化全量）**：
  1. 查询 UTF-8 字节长度 `<3` → 明确 `outcome="unsupported"`，零 postings/
     candidate 访问，不是 no-match；
  2. 对查询生成所有重叠 3-byte gram 并去重；查找各 gram postings list；任一
     gram 缺失 → `complete` 空 entries（零 candidate，数学上不可能有匹配）；
  3. 选最短 postings list 作为 driver，**逐条流式读取**，不从全量 symbol 表
     扫描、不物化全部 postings；其他查询 gram 用**显式计数的二分查找**做成员
     校验（不使用不透明的 C-level `bisect` 读取），包括每个 midpoint 探测
     读取和循环结束后的最终相等确认读取；只有通过全部 gram 成员的候选才去读
     原名 bytes 做最终字面精确复核（`name_bytes.contains(query_bytes)`：区分
     大小写、不 trim、不折叠/归一化 Unicode，`+ % _ *` 普通字符）；
  4. **硬预算**：每个查询同时有 driver 顺序读取预算
     `max_postings_entries_accessed=4096`、**总 postings 元素读取预算**
     `max_total_postings_reads=4096`（driver 读取 + 二分探测 +
     最终相等确认，三者之和 `total_postings_reads` 每次读取前检查，绝不超过
     预算）以及 `max_candidate_rows_accessed=4096`。任一预算在候选尚未被证实
     或 driver 未读尽时耗尽 → `outcome="partial"` + `partial_reason`
     （`postings_budget_exhausted` / `candidate_budget_exhausted`），**保留
     此前已发现的有序命中**，不假报 complete/no-match；若恰好读完 driver 且
     无需再读 postings，可以 `complete`；发现 K+1 个精确匹配立即 `truncated`；
  5. postings 访问、候选访问与命中数**分开统计**：
     `postings_entries_accessed` 是 driver 顺序读取数；
     `total_postings_reads` 是全部 postings 元素读取；
     `postings_membership_probes` 是二分子搜索探测读取数；
     `postings_membership_equality_reads` 是最终相等确认读取数；
     `gram_membership_checks` 是成员校验调用次数；
     `candidate_rows_accessed` 是通过全部 gram 成员后做原名 exact 复核的行数；
     `exact_matches_seen` 与 `entries_returned` 分别是精确命中数与返回数。
- **验证器**：独立离线全量 oracle（按 UTF-8 name 字节 + ID 排序、对原名做
  字节字面匹配），不只验证 Top-K 前缀：
  - `complete` 必须返回全部 oracle 匹配（`oracle total_matches == len(entries)`）
    且必须消费完整个 driver postings；
  - `truncated` 必须返回 K=20 且逐项等于 oracle Top-K，`oracle total >= K+1`
    且 `exact_matches_seen == K+1`；
  - `partial` 必须带合法 `partial_reason` 且确实命中对应预算（driver 读到
    4096 且 driver 尚有剩余，或 `total_postings_reads == 4096`，或
    `candidate_rows_accessed == 4096`），entries 必须等于 oracle Top-K 前缀且
    `exact_matches_seen == len(entries)`；空 entries 的 partial 仍是显式
    partial，不当作 no-match；
  - `unsupported` 必须查询字节 `<3`、零 entries/零访问、不得有
    partial_reason；
  - 任何 work 计数必须非负、`postings_entries_accessed <= 4096`、
    `total_postings_reads <= 4096`、`total_postings_reads ==
    postings_entries_accessed + postings_membership_probes +
    postings_membership_equality_reads`；任何不一致都会使 harness 非零退出。
  52 条基线/原型对拍全部一致（`all_baseline_validation_consistent=true`,
  `all_prototype_validation_consistent=true`）。

## 实测结果（52 条 = #111 36 条基线 + 16 条留出，K=20，硬预算 4096）

### 总体摘要

| 指标 | 全部 52 条 | #111 基线 36 条 | 留出 16 条 |
|---|---:|---:|---:|
| 查询数（supported / unsupported） | 52（46 / 6） | 36（33 / 3） | 16（13 / 3） |
| oracle Top-K 身份总数 | 471 | 348 | 123 |
| 其中 supported 查询 oracle Top-K | 371 | 288 | 83 |
| 其中 unsupported 查询 oracle Top-K | 100 | 60 | 40 |
| #108 基线恢复 Top-K（总） | 154 | 144 | 10 |
| #108 基线恢复 supported Top-K | 99 | 95 | 4 |
| #108 基线漏 Top-K（总） | 317 | 204 | 113 |
| #108 基线漏 supported Top-K | 272 | 193 | 79 |
| **原型恢复 Top-K（总 / supported）** | **355 / 355** | **285 / 285** | **70 / 70** |
| 原型漏 Top-K（总 / supported） | 116 / 16 | 63 / 3 | 53 / 13 |
| 从 #108 漏召回中恢复的 Top-K | 256 | 190 | 66 |
| 返回全部 oracle Top-K 身份的 supported 查询 | 43 / 46 | 32 / 33 | 11 / 13 |
| 有提升的查询数（收回 ≥1 个基线漏 Top-K） | 27 | 21 | 6 |
| 原型 outcome（complete / truncated / partial / unsupported） | 26 / 15 / 5 / 6 | 18 / 12 / 3 / 3 | 8 / 3 / 2 / 3 |
| 原型 partial_reason（postings_budget_exhausted / candidate_budget_exhausted） | 5 / 0 | 3 / 0 | 2 / 0 |
| #108 基线 outcome（budget_exhausted / truncated） | 48 / 4 | 32 / 4 | 16 / 0 |
| #108 基线部分空（其中 oracle 有命中） | 35（24） | 21（17） | 14（7） |
| **原型部分空（其中 oracle 有命中）** | **1（1）** | **0（0）** | **1（1）** |
| 原型 partial 数 | 5 | 3 | 2 |
| 原型 unsupported 数（其中 oracle 有命中） | 6（5） | 3（3） | 3（2） |
| 验证一致（baseline / prototype） | true / true | true / true | true / true |

说明：

- **严格总读预算改变了结果，不能沿用旧版“371/371、零 partial”结论**：
  - 46 条 supported 查询中，41 条为 `complete` 或 `truncated`（26+15），
    全部逐项与 oracle 一致，恢复其全部 **336/336** 个 oracle Top-K 身份；
  - 另外 **5 条**触发 `postings_budget_exhausted`（均为总读预算 4096 耗尽），
    分别为 `coal_list`（4/4 Top-K，partial 但保留了全部 Top-K）、
    `mach_syscall_name_table`（4/4）、`JECT_R`（8/11）、`proc_lock`（3/10）、
    `task_create`（0/6）；这 5 条共恢复 **19** 个 Top-K 身份，另漏 **16**
    个（因为 partial 在预算耗尽处停止，不是算法假报 complete）；
  - 合计 supported 恢复 **355/371**（95.69%），漏 **16/371**（4.31%），
    全部漏召回均来自上述 partial 查询（`JECT_R` 3、`proc_lock` 7、
    `task_create` 6）；#108 基线仅恢复 99/371 supported Top-K，原型收回其
    漏掉的 **256/272** 个 supported Top-K（16 个未收回均因总读预算 partial）；
  - 原型部分空从旧驱动口径的 0 变为 **1**（留出 `task_create`：partial
    0 entries，但 oracle 有 6 个命中，属于显式 partial，不是无结果）；
    #108 基线部分空为 35 条（其中 24 条 oracle 有命中）；
  - 5 条 partial 的 driver 读取为 139..339（均 <4096），但总读取都达到
    4096；这证明只统计 driver 会低估实际访问量，本版以 `total_postings_reads`
    进行硬限制后如实返回 partial。
- **unsupported 是明确第三类，不是无匹配**：6 条 unsupported 均为 <3 UTF-8
  字节（`_t`、`_S`、`_T`、`ab`、`é`、`_x`），其中 5 条 oracle 实际有命中
  （`_t` oracle 24593、`_S` 9969、`_T` 5780、`ab` 6774、`_x` 839；仅 `é`
  oracle 0）；它们合计持有 **100** 个 oracle Top-K 身份，全部不在原型返回中。
  #108 基线对短查询仍按原预算返回部分结果（如 `_t` 9、`_S` 20、`_T` 20、
  `ab` 6、`_x` 0）；原型把 `<3` 字节明确标成 `unsupported`，不能把原型
  `unsupported` 统计成“无结果”或忽略其 oracle 命中。若产品不能接受短查询
  unsupported，需要另设计回退/保留 #108 路径或扩展候选方案，不能直接上线。
- **查询工作量/延迟分布**（单进程 Python 原型，仅观察，非生产/SLO）：

| 指标（52 条） | min | p50 | p95 | p99 | max | mean | sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| postings_entries_accessed（driver 顺序读取） | 0 | 21 | 218 | 339 | 339 | 41.58 | 2,162 |
| total_postings_reads（硬上限 4096 总读取） | 0 | 161 | 4,096 | 4,096 | 4,096 | 769.65 | 40,022 |
| postings_membership_probes | 0 | 141 | 3,578 | 3,600 | 3,600 | 666.60 | 34,663 |
| postings_membership_equality_reads | 0 | 15 | 302 | 371 | 371 | 61.48 | 3,197 |
| gram_membership_checks | 0 | 16 | 303 | 372 | 372 | 61.63 | 3,205 |
| candidate_rows_accessed | 0 | 1 | 21 | 21 | 21 | 7.13 | 371 |
| exact_matches_seen | 0 | 1 | 21 | 21 | 21 | 7.12 | 370 |
| entries_returned | 0 | 1 | 20 | 20 | 20 | 6.83 | 355 |
| distinct_query_trigrams | 0 | 4 | 23 | 26 | 26 | 7.15 | 372 |
| prototype elapsed_ms | 0.0019 | 0.0780 | 0.7226 | 0.7681 | 0.7681 | 0.1706 | 8.8727 |
| #108 baseline scanned_rows | 104 | 4,096 | 4,096 | 4,096 | 4,096 | 3,798.56 | 197,525 |
| #108 baseline sqlite_vm_steps | 1,046 | 40,966 | 40,966 | 40,966 | 40,966 | 37,991.58 | 1,975,562 |
| #108 baseline elapsed_ms（probe） | 0.1194 | 3.4912 | 3.6255 | 7.5335 | 7.5335 | 3.2941 | 171.2937 |

注意：prototype 是 Python 内存 postings 原型；baseline 是 Rust 离线 probe 的
单次库调用计时；两者均非 warm-server/SLO 对比，仅记录观测。`total_postings_reads`
包含 driver、二分探测和最终相等确认读取；`postings_entries_accessed` 单独
保留 driver 顺序读取口径；`candidate_rows_accessed` 是完成全部 gram 成员校验
后做原名 exact 复核的行数；`exact_matches_seen` 与 `entries_returned` 单独
统计，均不与 postings 读取混用。留出 `proc_lock` 在预算内只处理到 3 个命中
（driver 223、total 4096），`task_create` 在预算内尚未到达首个真实命中
（driver 217、total 4096，partial 空 entries）。

### 触发硬预算的 5 条查询（显式 partial，均保留此前有序命中）

| id | query | outcome | partial_reason | entries | oracle Top-K | recovered | oracle total | driver postings | total postings reads | probes | equality reads | candidate rows | exact matches |
|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| lex_mid_25pct | `coal_list` | partial | postings_budget_exhausted | 4 | 4 | 4 | 4 | 339 | 4096 | 3399 | 358 | 4 | 4 |
| lex_mid_55pct | `mach_syscall_name_table` | partial | postings_budget_exhausted | 4 | 4 | 4 | 4 | 218 | 4096 | 3576 | 302 | 4 | 4 |
| mid_JECT_R | `JECT_R` | partial | postings_budget_exhausted | 8 | 11 | 8 | 11 | 139 | 4096 | 3586 | 371 | 9 | 8 |
| holdout_sparse_proc_lock | `proc_lock` | partial | postings_budget_exhausted | 3 | 10 | 3 | 10 | 223 | 4096 | 3600 | 273 | 3 | 3 |
| holdout_sparse_task_create | `task_create` | partial | postings_budget_exhausted | 0 | 6 | 0 | 6 | 217 | 4096 | 3578 | 301 | 0 | 0 |

### 留出 16 条逐条结果摘要

| id | query | prototype outcome | proto entries | oracle Top-K | proto recovered | baseline outcome | baseline entries | baseline recovered | driver postings | total postings reads | candidates | exact matches | proto ms |
|---|---|---|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|
| holdout_short_ab | `ab` | unsupported | 0 | 20 | 0 | budget_exhausted | 6 | 6 | 0 | 0 | 0 | 0 | 0.0019 |
| holdout_short_e_acute | `é` | unsupported | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0 | 0 | 0.0023 |
| holdout_short_underscore_x | `_x` | unsupported | 0 | 20 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0 | 0 | 0.0021 |
| holdout_boundary_zhong | `中` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0 | 0 | 0.0040 |
| holdout_literal_plus_operator | `operator+` | complete | 6 | 6 | 6 | budget_exhausted | 0 | 0 | 6 | 434 | 6 | 6 | 0.0950 |
| holdout_literal_star_void | `void*` | complete | 1 | 1 | 1 | budget_exhausted | 0 | 0 | 1 | 19 | 1 | 1 | 0.0142 |
| holdout_literal_underscore | `a_b` | truncated | 20 | 20 | 20 | budget_exhausted | 0 | 0 | 21 | 21 | 21 | 21 | 0.0637 |
| holdout_literal_percent_no_hit | `a%b` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0 | 0 | 0.0032 |
| holdout_nfc | `café` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0 | 0 | 0.0043 |
| holdout_nfd | `cafe\u0301` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0 | 0 | 0.0044 |
| holdout_false_candidate_abcde | `abcde` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 4 | 22 | 0 | 0 | 0.0108 |
| holdout_sparse_proc_lock | `proc_lock` | partial | 3 | 10 | 3 | budget_exhausted | 0 | 0 | 223 | 4096 | 3 | 3 | 0.6535 |
| holdout_sparse_task_create | `task_create` | partial | 0 | 6 | 0 | budget_exhausted | 0 | 0 | 217 | 4096 | 0 | 0 | 0.6337 |
| holdout_high_error | `error` | truncated | 20 | 20 | 20 | budget_exhausted | 4 | 4 | 58 | 1139 | 21 | 21 | 0.2455 |
| holdout_high_result | `result` | truncated | 20 | 20 | 20 | budget_exhausted | 0 | 0 | 34 | 1032 | 21 | 21 | 0.2705 |
| holdout_no_hit_absent_gram | `holdout_absent_qzxv_trigram` | complete | 0 | 0 | 0 | budget_exhausted | 0 | 0 | 0 | 0 | 0 | 0 | 0.0152 |

（36 条 #111 基线逐条结果仍在 `docs/data/symbol-substring-trigram-xnu-f6217f8.results.json`
的 `queries` 数组中，保留原 36 条顺序；例如 `high_thread` 从基线 6/20 恢复
到 20/20、`high_buf` 从 0/20 到 20/20、`lex_late_9999pct` 从 0/2 到 2/2、
`medium_syscall` 从 0/20 到 20/20；3 条短查询 `_t`/`_S`/`_T` 为 unsupported；
`coal_list`、`mach_syscall_name_table`、`JECT_R` 3 条基线查询因总读预算为
partial。）

## 负控与测试

`python3 tools/test_bench_symbol_substring_trigram.py -v` → **13 passed**：

- `test_baseline_36_is_unchanged_and_holdout_has_required_independent_queries`：
  验证 #111 36 条 SHA/数量/顺序未变、留出 16 条成员不重复、必需 tag、
  NFC/NFD 字节不同、短查询/3 字节边界存在。
- `test_build_index_dedupes_repeated_and_overlapping_grams`：重叠 gram、同名内
  重复 gram 去重、raw/postings/duplicate 计数与查询 exact 顺序。
- `test_same_name_distinct_ids_keep_order_and_are_not_merged`：同名不同 ID
  保留全部身份、按 `(name bytes, id)` 稳定排序、不合并。
- `test_false_candidates_are_exact_rechecked`：`abc_bcd_cde` 含全部单 gram 但
  不含连续 `abcde`，exact 复核拒绝假候选。
- `test_dense_false_candidate_total_postings_reads_are_budgeted_10k_and_100k`：
  复核反例规格的 10k/100k 稠密假候选（前 5,000 个 `abc_x_bcd`，其余 `bcd`，
  查询 `abcd`）；用 `CountingSequence.__getitem__` 统计每次真实元素读取，
  验证 10k（driver 267 / total 4096 / probes 3563 / equality 266）和
  100k（driver 220 / total 4096 / probes 3657 / equality 219）实际读取均
  等于报告的 `total_postings_reads=4096`，结果均为 partial 空 entries，
  不会假报 complete/no-match。
- `test_total_postings_read_boundary_and_partial_keeps_prior_ordered_matches`：
  总读边界正负控（1 个 `abcd` 恰好 3 次读取 complete；预算 2 时在相等确认
  前耗尽返回 partial 且未证实候选不返回；单 gram 4 命中恰好 4 次读取
  complete、5 命中时 budget=4 保留前 4 条为 partial）；以及先有真实命中
  `[1,2]`、后续稠密假候选耗尽预算时 partial 仍保留 `[1,2]` 有序结果。
- `test_literal_unicode_nfc_nfd_and_plus_percent_underscore_star`：NFC/NFD 区分、
  `+`/`%`/`_`/`*` 字面、`%` 不当通配符。
- `test_k_plus_1_boundary_and_no_merge`：20 命中 complete、21 命中 truncated
  且只返回前 20。
- `test_unsupported_short_queries_are_distinct_from_no_match`：1/2 字节与 2 字节
  UTF-8 `é` 为 unsupported 且零访问；3 字节 UTF-8 `中` 支持；缺失 gram 为
  complete 空且零 candidate。
- `test_postings_and_candidate_budgets_return_explicit_partial_never_empty_no_match`：
  小预算下 driver postings partial 与 candidate partial（假候选先耗尽候选
  预算、真实命中在预算外导致空 entries partial）均明确 `partial`，验证器
  拒绝伪装 complete。
- `test_validator_negative_controls_are_structured_and_can_fail`：错终态、少
  返回、乱序、合并身份、错误 partial reason/预算计数/前缀、short 伪报 complete、
  long 伪报 unsupported、超预算/work 计数错均实际失败且返回结构化字符串 issues。
- `test_validator_rejects_total_read_budget_and_work_negative_controls`：
  `total_postings_reads` 超总预算、三项读数和不等、无预算耗尽却报 postings
  partial、complete 未消费完 driver postings 均被严格验证器拒绝。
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

python3 tools/test_bench_symbol_substring_trigram.py -v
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
  --out ~/openxref-bench/symbol-substring-trigram-111-budget-20261223
# exit 0; status=success; 52/52 baseline+prototype validation consistent; archived #111 36/36 match
```

（脚本实际参数为 `--corpus/--index/--probe/--baseline-queries/--holdout-queries/
--recall-results/--out`；`--recall-results` 可省略，省略时不做 #111 归档 36 条
交叉核对但仍会用 probe 计算 52 条 #108 基线。）

## 结论与边界（仅据本测量）

1. **收益与代价（严格总读预算下）**：在固定 XNU 399,018 symbols 快照、同
   #111 36 条 + 16 条留出查询上，UTF-8 3-byte gram 候选原型对 46 条
   supported 查询恢复 **355/371** 个 oracle Top-K 身份（#108 基线仅恢复
   99/371），收回 #108 基线漏掉的 **256/272** 个 supported Top-K；41 条
   complete/truncated 结果逐项与 oracle 一致。原 sidecar 4.58MB（约 0.5% 快照
   SQLite）、Python 构建 1.75s、查询 p50 0.078ms / p95 0.723ms（与基线 probe
   p50 3.49ms 仅作观察，非生产对比）。
2. **严格有界性下必须承认的限制**：
   - 5 条 supported 查询在总 postings 读取硬预算 4096 下返回显式 `partial`
     （基线 3 条 + 留出 2 条）；其中 2 条已保留完整 Top-K（`coal_list` 4/4、
     `mach_syscall_name_table` 4/4），3 条未完整（`JECT_R` 8/11、`proc_lock`
     3/10、`task_create` 0/6），共漏 16 个 supported Top-K；`task_create`
     是 1 条 partial 空 entries 且 oracle 有 6 个命中，不能当作无结果；
   - 短于 3 字节查询（共 6 条）明确 `unsupported`，它们持有 100 个 oracle
     Top-K 身份（其中 5 条 oracle 有命中）；若产品要求短查询保持现有 #108
     行为，必须保留回退路径或设计其他索引策略，不能直接把 unsupported 当
     无结果上线；
   - Python 原型 RSS 390,848KB / 构建 1.75s 包含解释器与完整 symbol 行，不代表
     生产 Rust 内存/耗时；要上线必须另立生产设计票评估 Rust sidecar 内存布局、
     增量/重建维护成本、与现有 schema/预算/API/Web 契约的取舍；
   - 本样本 5 条查询触发了总读预算（旧版仅 driver 口径时未触发），说明
     “固定总读取预算 4096”本身会限制高频/多 gram 查询；是否提高预算、改进
     成员交集算法（如利用有序性减少探测）或分层索引，需要后续另行评估，
     不能在本次原型中悄悄放宽。
3. **结论**：数据支持“单独评估候选加速索引”的方向（对 ≥3 字节 supported
   查询 Top-K 恢复 355/371，远高于 #108 基线 99/371），但**本票不扩到生产**：
   不改正式 schema/索引格式/运行时/API/Web/默认预算，不宣称 AOSP 检全或
   SLO；总读硬预算下的 5 条 partial（含 1 条 partial 空）、短查询 unsupported
   语义与生产 Rust sidecar 成本是是否继续的前置决策条件。

## 限制

- 单一固定 XNU L1 heuristic 快照；52 条固定查询（36+16）不是随机总体估计，
  不外推 AOSP/其他仓库。
- Python 离线原型；构建耗时、查询耗时、RSS 是单进程观察值（无 cache drop、
  无 SLO 阈值），包含 Python 解释器与一次性加载的 symbol 行，不代表生产实现。
- sidecar 是原型专用二进制编码，不是生产索引格式；查询不改/不写快照。
- `<3` 字节查询明确 unsupported，不作为 no-match；`partial` 独立于 no-match；
  本次样本有 5 条 partial（1 条 partial 空 entries，oracle 有命中），并有
  10k/100k 稠密假候选及总读边界的合成正负控。
- 未做并发/多进程/热更新/增量重建/压缩调参/内存上限或 AOSP 规模测试。
