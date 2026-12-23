# 符号名子串 UTF-8 三字节 gram Rust 离线探针与内存/构建/查询成本对照（#113）

本文件记录 #113 的**离线 Rust 探针 + 内存布局、构建/查询成本对照**：从同一个
固定公开 XNU 快照的同一只读 generation 加载符号表，在 Rust 进程内构建独立的
UTF-8 三字节 gram 候选索引并与 #108 baseline / #112 Python 原型逐项对照。

**边界**：本票只交离线探针、测试和测量；**不写持久 sidecar**，不改正式索引格式、
默认路径、服务/API/Web 或发布，不改现有 #108 短查询行为，不宣称 AOSP 检全，不以
“更快”作为通过条件；是否值得进入持久 sidecar 切片由本票实测提供依据、不预设结论。
本票没有实现或测试 baseline+prototype 拼接路由，**不把拼接推算当已实现**。

可复跑工具与产物：

- Rust 离线模块：`crates/xref-index/src/symbol_trigram_offline.rs`
- Rust 探针示例：`crates/xref-index/examples/symbol_substring_trigram_probe.rs`
- Rust 单测/集成测试：`crates/xref-index/tests/symbol_substring_trigram.rs` 及模块内单测
- 离线对照 harness：`tools/bench-symbol-substring-trigram-rust.py`
- harness 负控测试：`tools/test_bench_symbol_substring_trigram_rust.py`
- 固定查询集：`tools/symbol-substring-recall-queries.json`（#111 36 条原序）+ `tools/symbol-substring-trigram-holdout-queries.json`（#112 16 条冻结留出）
- 归档结构化结果：
  - `docs/data/symbol-substring-trigram-rust-xnu-f6217f8.manifest.json`
  - `docs/data/symbol-substring-trigram-rust-xnu-f6217f8.results.json`

## 固定快照与探针身份（与 #111/#112 同一 XNU 索引）

- 语料：公开仓 `apple-oss-distributions/xnu` 固定 commit
  `f6217f891ac0bb64f3d375211650a4c1ff8ca1ea`（`xnu-12377.1.9`），干净
  checkout：5,698 tracked / 81,118,870 bytes / digest
  `2cff3857b1315618e4b3860e0875e4fba8901a452a943ecd55182c30189b472a`。
- 只读快照：#111/#112 归档索引 generation `gen-1797987372992`，format 22，
  extractor 43，builder commit `1900462`（`dirty=false`），manifest SHA-256
  `90155df7006f586f6d5e50e0db57770d15c4cc06067cecb1a6519cb7bd2c33a0`，
  `index.sqlite` SHA-256
  `8e9577543e12641544a352acbaf7328ba14eb331ca0ff7e9531b5bcd41cbef3a`
  （909,811,712 bytes），实际 **399,018 symbols**（files 5,683 / refs
  2,215,111）。测量前后 `CURRENT`、`manifest.json`、`index.sqlite` 指纹完全
  一致（`snapshot_read_only_verified=true`）。
- Rust 探针绑定（`binding`）：
  - `snapshot_id=gen-1797987372992`；
  - `database_path=/home/wangxiaojian3/openxref-bench/symbol-substring-recall-111-final2/index/generations/gen-1797987372992/index.sqlite`（canonical 绝对路径）；
  - `read_only=true`，`symbol_count=399018`；
  - `symbol_table_fingerprint=blake3:e14310341a1267bceaa9ca6c1ce50909c00960f6eeb595da7b2703e2b198cafa`（对按 `(name UTF-8 字节, id)` 排序的 `(id,name,scheme,kind,lang,container)` 做明确长度前缀编码后 blake3）；
  - 探针二进制由实现提交 `9f05741013589abd7cee35b045101bd8dc77aa13` 干净
    构建（`dirty=false`，version 0.1.0，index_format 22，静态 musl Linux
    x86_64，3,467,736 bytes，SHA-256
    `19f49974ef770832692ead71653d95f5b75bb45b69d3b0efe8b110afbfb0829a`）。
    后续复审只补了报告输出边界 guard（输出必须在索引树外且 `create_new`
    不覆盖既有文件）和临时索引正负控，未改查询/索引实现，按复审要求未重跑
    本轮 XNU 成本测量，上述测量数字仍来自该干净二进制。
  - 本票最终交付的 main SHA（追加文档/归档后的提交）见 issue #113 评论；探针
    本身只包含 #113 离线模块/示例改动，未触碰生产 searcher/server/API/Web。

## 显式绑定入口与离线实现

- **窄入口、不允许外部拼表/换快照**：
  `OfflineTrigramIndex::open_generation(index_dir, generation)` 只接受索引目录
  和显式 generation；内部通过既有已验收的
  `Searcher::open_generation(Path::new(""), index_dir, generation)` 打开，
  复用其 snapshot/store 规范路径 + meta.generation 校验，并再次确认
  `store.is_read_only()`；随后从只读 SQLite 读取 symbols，释放连接后在内存中
  保留符号表与 postings。（#114 为满足输入严格只读，离线符号加载改为
  manifest generation/format + SQLite meta/relationship 校验后用
  `mode=ro&immutable=1` 读取，避免普通 WAL 只读连接创建/触碰
  `index.sqlite-shm`；#113 归档测量二进制 `9f057410` 仍是当时的实现。）模块**没有**接受 `Vec<Symbol>`、外部符号表或切换到
  另一 generation 的构造/查询入口；索引字段私有。
- **查询也强制 pin**：`OfflineTrigramIndex::query(snapshot_id, query)` 要求显式
  `snapshot_id` 等于绑定 generation；不一致返回 typed
  `OfflineTrigramError::SnapshotMismatch { requested, loaded }`，在任何访问前
  拒绝；打开缺失/错误 generation 返回 typed
  `OfflineTrigramError::BoundOpen { index_dir, generation, message }`；防御性
  检查读只读 store 失败返回 `StoreNotReadOnly`。
- **符号表与 gram 构建**：只读 `SELECT id, name, scheme, kind, lang, container
  FROM symbols`，按 `(name UTF-8 字节, symbol_id)` 升序排序；对名字字节生成所有
  重叠 3-byte gram，同一 symbol 内重复 gram 只写一次 postings；不足 3 字节的
  symbol 记录为 skipped（不可能包含长度 ≥3 的查询）。索引统计与 #112 Python
  原型逐项一致（`rust_index_stats_match_python_112=true`）：
  - symbols_total 399,018 / skipped short 29,955 / indexed 369,063；
  - raw trigram occurrences 3,729,285 / duplicate removed 41,687；
  - distinct grams 32,723 / postings entries 3,687,598 / min 1 / max 12,570 / mean 112.6913。
- **查询语义（与 #112 同口径）**：
  1. `<3` UTF-8 byte → `unsupported`，零 postings/candidate 访问，不是 no-match；
  2. 查询 trigram 去重、查找 postings；缺失 gram → `complete` 空 entries、零
     postings/candidate 读取；
  3. 最短 postings 列表作 driver，逐条流式读取；其他 gram 用显式计数的二分查找
     （每个 midpoint 探测读取 + 最终相等确认读取都计入），不使用不透明 `bisect`；
     只有通过全部 gram 成员的候选才读原名做 `name.contains(query)` 字面精确
     复核（区分大小写、不 trim、不折叠/归一化 Unicode，`+ % _ *` 普通字符）；
  4. **硬预算**：`total_postings_reads=4096` 覆盖 driver 顺序读 + 二分探测 +
     最终相等确认，逐个读取前检查、绝不超限；同时保留 driver 4096 与独立
     `candidate_rows_accessed=4096` 上限；耗尽在 driver 未读尽或当前候选未证实
     时返回 `partial` 并**保留此前有序命中**，不假报 complete；恰好消费完
     driver 且无需更多读取才是 complete；发现 K+1 个寻址命中立即 truncated；
  5. 结果按 `(name UTF-8 bytes, symbol_id)` 排序，同名不同 ID 不合并；
  6. work 分开记录 driver 读取、总读取（硬上限）、二分探测、相等确认、成员
     检查次数、候选核验行数、精确命中与返回数。查询不复制/物化全量 postings
     或符号名单；driver 选择只用 list 长度，二分按索引读取；测试 wrapper
     `CountingList` 独立统计每次真实 `seq_get` 读取，验证与报告总读完全相等。
- **严格验证器（harness 与测试）**：独立全量 oracle 按 `(name bytes, id)` 和
  字面 byte 包含计算；完整结果必须逐项等于全部 oracle 匹配并消费完 driver；
  truncated 必须等于 K=20 Top-K 且 `exact_matches_seen=21`；partial 必须是
  oracle Top-K 前缀且确实命中声明预算（总读/driver/candidate）、`exact_matches_seen==len(entries)`；
  unsupported 必须查询 <3 bytes、零访问、无 partial_reason；任何字段/排序/
  工作计数不一致都以结构化 issues 拒绝。
- **无持久 sidecar 与输出边界**：Rust 探针只写一个 JSON 报告（`--out`）及
  harness 的查询/基线/归档 JSON；输出目录中不存在 `trigram-index.bin`（检查
  `persistent_sidecar_written=false`），不写索引库/CURRENT。
  `validate_report_output_path` 要求 `--out` 在规范化索引树之外且目标路径不
  存在（包括经符号链接/`..` 指回索引树；任意索引内路径都 typed
  `OutputPathInsideIndex`），并对索引关键文件名 `CURRENT` / `index.sqlite` /
  `manifest.json` 无论路径在哪都显式 typed `OutputPathReservedName` 拒绝；
  `write_report_new` 用 `create_new` 独占创建，**绝不覆盖既有文件**（树外既有
  文件也 typed `OutputPathAlreadyExists` 拒绝）；`--out` 省略时仍写 stdout，
  正常树外新报告路径可用。Python harness 的 `--out` 目录同样先验证在索引树
  外、非关键文件名、非既有文件/非空目录，且其 JSON 写文件用独占创建保护。

## 测试与负控（本地 WSL Linux）

- `cargo test --locked -p xref-index --lib symbol_trigram_offline` → **6 passed**：
  - `report_output_must_be_outside_index_tree_and_never_overwrite_existing`：
    临时索引负控——索引内 `CURRENT`/`index.sqlite` 以及任意路径下这三个关键文件名
    `CURRENT`/`index.sqlite`/`manifest.json` typed `OutputPathReservedName` 拒绝；
    索引内新路径、`..` 绕回索引树路径及指向 `CURRENT` 的符号链接 typed
    `OutputPathInsideIndex` 拒绝且内容逐字节不变、新文件未创建；树外既有文件绝不
    覆盖；正常树外新报告（含自动创建父目录）正控成功，重复写入被拒绝；
  - `dense_false_candidate_total_postings_reads_are_budgeted_10k_and_100k`：
    10k/100k 稠密假候选（前 5,000 个 `abc_x_bcd`、其余 `bcd`，查询 `abcd`），
    `CountingList` 独立计数：两组 `total_postings_reads=4096`，实际元素读取
    分别完全等于 4096；10k driver=267/probes=3563/equality=266，100k
    driver=220/probes=3657/equality=219；都是显式 partial 空 entries；
  - `zero_exact_unproven_and_k_plus_one_last_read_boundaries`：预算 0 返回
    partial 空；单 `abcd` 恰好 3 次读（driver1+probe1+equality1）complete，
    预算 2 在相等确认前耗尽返回 partial 不返回未证实候选；单 gram 21 个匹配
    恰好最后一读观察到 K+1 → truncated，少一读则为 partial；
  - `partial_retains_prior_ordered_matches_when_later_false_candidates_exhaust_budget`：
    真命中 `[1,2]` 后稠密假候选耗尽总读预算，partial 保留 `[1,2]`；
  - `candidate_verification_budget_is_separate_from_postings_reads`：候选核验
    1 行上限造成 `candidate_budget_exhausted` partial，与 postings 读预算分离；
  - `same_name_unicode_literal_false_candidate_and_unsupported_semantics`：同名
    多 ID 不合并、`abcde` 假候选 exact 复核、NFC/NFD、字面 `+ % _ *`、缺失
    gram、`中` 3 字节边界、`a/ab/é` unsupported。
- `cargo test --locked -p xref-index --test symbol_substring_trigram` → **1 passed**：
  `real_git_a_b_fixed_snapshots_bind_identity_and_reject_mismatch`：真实 Git 仓库
  两个 commit A/B 建出两个 generation，A/B 绑定指纹/路径/计数正确且互不串；
  A 查询与独立 SQLite oracle 一致、B 含新增不含删除、dirty worktree 不泄漏；
  A pin B / B pin A 返回 typed `SnapshotMismatch`，缺失 generation 返回 typed
  `BoundOpen`；已有 #108 `symbol_name_substring_top_k` 在同一 generation 上
  行为仍原样（短查询未迁移）；CURRENT 回滚不影响显式绑定实例。
- `python3 tools/test_bench_symbol_substring_trigram_rust.py -v` → **5 passed**：
  36+16 冻结集合/顺序 SHA；strict validator 负控（complete 漏 oracle 匹配/
  未消费完 driver/错序/错 pin/读数和不等/超预算；truncated 少条目/无 K+1；
  partial 未命中预算/候选未达上限；unsupported 伪报 complete、返回条目或对
  ≥3 字节伪报 unsupported）；`test_harness_output_dir_must_be_outside_index_and_not_overwrite`：
  harness `--out` 在索引内/关键文件名（`CURRENT`/`index.sqlite`/`manifest.json`）
  /既有文件/非空目录均拒绝且不改内容，树外空目录/新路径正控通过。
- 既有 #108/#112 测试未修改；CI package job 新增了 Rust harness 负控步骤
  （`python3 tools/test_bench_symbol_substring_trigram_rust.py -v`）；Rust 测试由
  现有 `cargo test --locked --workspace` 覆盖。

## 固定 XNU 52 条对照结果（同一 oracle、同一只读快照）

52 条查询成员/顺序与 #112 完全一致（36 基线 +16 留出，combined order SHA-256
`239d17ad6a75996ddb2f27f203bcd3019c750887bcfe06f64bc465089d24fe3e`）。harness
重跑 #108 probe 52 条并与 #112 归档 baseline 逐项一致（`compared=52`,
`all_match=true`），与 #111 归档 36 条逐项一致（`compared=36`,
`all_match=true`）；Rust 与 Python #112 的全部 52 条结果（outcome/
partial_reason/entries 身份与顺序/work 各计数）**逐项相等**
（`rust_vs_python_all_match=true`，mismatches=[]）；独立 oracle 验证全部一致
（baseline/python/rust validation failures 均为空）。

| 指标 | #108 baseline | Python #112 | Rust #113 |
|---|---:|---:|---:|
| 查询数（全部 / trigram supported / <3 字节） | 52（46 / 6） | 52（46 / 6） | 52（46 / 6） |
| outcome 计数 | budget_exhausted 48 / truncated 4 | complete 26 / truncated 15 / partial 5 / unsupported 6 | complete 26 / truncated 15 / partial 5 / unsupported 6 |
| partial（budget_exhausted）reason 计数 | budget_exhausted 48 | postings_budget_exhausted 5 / candidate_budget_exhausted 0 | postings_budget_exhausted 5 / candidate_budget_exhausted 0 |
| 返回条目数合计（含短查询 baseline 观测） | 154 | 355 | 355 |
| 恢复 oracle Top-K（总 / supported） | 154 / 99 | 355 / 355 | 355 / 355 |
| 漏 oracle Top-K（总 / supported） | 317 / 272 | 116 / 16 | 116 / 16 |
| 从 #108 基线漏召回中恢复 Top-K | - | 256 | 256 |
| 部分空结果（其中 oracle 有命中） | 35（24） | 1（1） | 1（1） |
| unsupported 数（其中 oracle 有命中） | -（短查询 baseline 返回 55 条观测） | 6（5） | 6（5） |
| 短查询（<3 字节）返回条目数合计 | 55 | 0（all unsupported） | 0（all unsupported） |
| 全部验证一致 | true | true | true |

说明：

- **Rust 与 Python #112 在固定样本上完全同结果**：46 条 supported 查询中
  41 条 complete/truncated 与 oracle 逐项一致（覆盖 336/336 Top-K），5 条因
  总 postings 读取硬预算 4096 返回显式 partial（与 #112 同一组：`coal_list`
  4/4、`mach_syscall_name_table` 4/4、`JECT_R` 8/11、`proc_lock` 3/10、
  `task_create` 0/6 partial 空 entries）；supported Top-K 恢复 **355/371**
  （95.69%），漏 16/371；从 #108 基线漏召回中恢复 **256/272**。
- 6 条短查询（`_t`、`_S`、`_T`、`ab`、`é`、`_x`，均 <3 UTF-8 字节）在
  Python/Rust trigram 原型中明确 `unsupported`（零读取、不是无结果）；#108
  基线仍按原行为返回 55 个条目（观测值，见下表），本票**没有**把它们与
  prototype 拼接成路由结果，也不把拼接数当已实现。
- 5 条 partial 的 driver 读取为 139..339，但总 postings 读取均达到 4096；
  `task_create` 是唯一 partial 空 entries 且 oracle 有 6 个命中，仍是显式
  partial 不是 no-match。

### 短查询分列（baseline 行为保留，未拼接）

| id | query | UTF-8 bytes | oracle total | baseline outcome | baseline entries | baseline symbol_ids（观测，未拼接） | Python #112 | Rust #113 |
|---|---|---:|---:|---|---:|---|---|---|
| high_underscore_t | `_t` | 2 | 24593 | budget_exhausted | 9 | [19406, 19411, 19409, 19407, 19412, 19403, 224105, 224299, 50898] | unsupported | unsupported |
| dense_early_underscore_S | `_S` | 2 | 9969 | truncated | 20 | [224522, 379025, 159530, 362997, 183522, 19340, 19341, 246043, 246044, 266511, 2623, 3092, 2771, 2772, 2773, 2774, 2775, 2776, 2777, 2778] | unsupported | unsupported |
| dense_early_underscore_T | `_T` | 2 | 5780 | truncated | 20 | [224522, 379025, 379024, 171296, 355256, 107358, 266514, 266518, 266515, 266519, 266510, 266511, 266520, 208164, 2784, 2754, 2789, 2837, 2841, 2851] | unsupported | unsupported |
| holdout_short_ab | `ab` | 2 | 6774 | budget_exhausted | 6 | [301775, 303558, 348272, 348270, 2657, 2656] | unsupported | unsupported |
| holdout_short_e_acute | `é` | 2 | 0 | budget_exhausted | 0 | [] | unsupported | unsupported |
| holdout_short_underscore_x | `_x` | 2 | 839 | budget_exhausted | 0 | [] | unsupported | unsupported |

### 触发总读硬预算的 partial 查询

| id | query | baseline #108 | Python #112 | Rust #113 | entries | oracle Top-K | recovered | oracle total | driver | total reads | probes | equality | candidates | exact |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| lex_mid_25pct | `coal_list` | budget_exhausted / 0 entries | partial / 4 entries | partial（postings_budget_exhausted）/ 4 entries | 4 | 4 | 4 | 4 | 339 | 4096 | 3399 | 358 | 4 | 4 |
| lex_mid_55pct | `mach_syscall_name_table` | budget_exhausted / 0 entries | partial / 4 entries | partial（postings_budget_exhausted）/ 4 entries | 4 | 4 | 4 | 4 | 218 | 4096 | 3576 | 302 | 4 | 4 |
| mid_JECT_R | `JECT_R` | budget_exhausted / 0 entries | partial / 8 entries | partial（postings_budget_exhausted）/ 8 entries | 8 | 11 | 8 | 11 | 139 | 4096 | 3586 | 371 | 9 | 8 |
| holdout_sparse_proc_lock | `proc_lock` | budget_exhausted / 0 entries | partial / 3 entries | partial（postings_budget_exhausted）/ 3 entries | 3 | 10 | 3 | 10 | 223 | 4096 | 3600 | 273 | 3 | 3 |
| holdout_sparse_task_create | `task_create` | budget_exhausted / 0 entries | partial / 0 entries | partial（postings_budget_exhausted）/ 0 entries | 0 | 6 | 0 | 6 | 217 | 4096 | 3578 | 301 | 0 | 0 |

## Rust 构建、内存与查询成本测量

环境（探针在计算云单进程观测，保留在 manifest/results 中）：Linux
`5.4.0-148-generic` x86_64，AMD EPYC 7763 64-Core；Python 侧 `os.cpu_count()=256`，
Rust `available_parallelism()=64`（容器亲和性/并行度口径不同）；RAM
528,179,952 KB；起始 load average `[11.84, 12.62, 15.30]`；未 drop OS page cache；
静态 musl 二进制 3,467,736 bytes；`repeats=100`（每查询 1 次首次执行 +
100 次重复计时，共 5,200 个重复样本）；单机单进程观测，无 SLO 阈值。

| 项目 | 数值 / 说明 |
|---|---|
| 探针二进制 | commit `9f05741013589abd7cee35b045101bd8dc77aa13` dirty=`false` version=`0.1.0` index_format=22；SHA-256 `19f49974ef770832692ead71653d95f5b75bb45b69d3b0efe8b110afbfb0829a`；3,467,736 bytes（静态 musl Linux x86_64） |
| 绑定身份 | generation `gen-1797987372992`；`read_only=True`；`symbol_count=399018`；数据库 `/home/wangxiaojian3/openxref-bench/symbol-substring-recall-111-final2/index/generations/gen-1797987372992/index.sqlite`；指纹 `e14310341a1267bceaa9ca6c1ce50909c00960f6eeb595da7b2703e2b198cafa` |
| 索引统计 | symbols_total=399,018；skipped_short=29,955；indexed=369,063；raw_occurrences=3,729,285；duplicate_removed=41,687；distinct_grams=32,723；postings_entries=3,687,598；min=1 max=12,570 mean=112.6913 |
| 构建 open_searcher（ms） | 51.4785 |
| 构建 load_symbols（ms） | 237.4969 |
| 构建 sort_symbols（ms） | 156.9154 |
| 构建 symbol_table_fingerprint（ms） | 182.4476 |
| 构建 build_postings（ms） | 112.3747 |
| 构建 total_build（ms） | 745.7452 |
| 探针进程墙钟（秒） | 0.8509 |
| 进程 RSS 打开前（KB） | 924 |
| 进程 RSS 打开 searcher/store 后（KB） | 18,020 |
| 进程 RSS 读取 symbols 后（KB） | 94,052 |
| 进程 RSS 释放 store 后（KB） | 91,792 |
| 进程 RSS 排序后（KB） | 91,792 |
| 进程 RSS 构建 postings 后（KB） | 116,752 |
| 进程 RSS 查询后 / VmHWM 峰值（KB） | 117,508 / 117,508（约 114.75 MiB） |
| 逻辑估算：symbol struct（bytes） | 51,074,304 |
| 逻辑估算：symbol 文本 payload（bytes） | 13,233,898 |
| 逻辑估算：postings ordinals payload（bytes） | 14,750,392 |
| 逻辑估算：postings Vec header（bytes） | 785,352 |
| 逻辑估算：postings gram keys（bytes） | 98,169 |
| 逻辑估算：HashMap bucket 估算（bytes / capacity） | 1,892,352 / 57,344 |
| 逻辑估算：其他 struct/绑定文本（bytes） | 353 |
| **逻辑估算合计（bytes / MiB）** | **81,834,820 / 78.04** |

说明：

- **构建耗时**（探针内部计时）：open searcher 51.48 ms + 读取 symbols
  237.50 ms + 排序 156.92 ms + 符号表指纹 182.45 ms + 构建 postings
  112.37 ms；`total_build_ns=745,745,192`（745.75 ms，包含指纹/逻辑大小记账与
  阶段间开销）。探针进程墙钟 0.8509 s（含 52 条查询首次 + 5,200 次重复及 JSON
  输出）。
- **结构逻辑大小与进程 RSS 分开**：
  - 逻辑估算合计 **81,834,820 bytes（约 78.04 MiB）**，由 `SymbolSubstringEntry`
    struct 51,074,304 B、字符串 payload 13,233,898 B、postings ordinal payload
    14,750,392 B、Vec header 785,352 B、gram key 98,169 B、HashMap bucket 估算
    1,892,352 B（capacity 57,344 项）、HashMap struct 48 B、绑定文本 281 B、
    symbols Vec struct 24 B 组成；这是**结构逻辑估算**（字符串/ordinal 按长度，
    HashMap bucket 按显式公式，不含 allocator metadata/对齐 slack、SQLite 缓冲、
    栈/二进制）。
  - 进程 RSS：打开前 924 KB → 打开/加载 snapshot store 后 18,020 KB → 读取
    symbols 后 94,052 KB → 释放 store 后 91,792 KB → 排序后 91,792 KB → 构建
    postings 后 116,752 KB → 查询后 117,508 KB；峰值 VmHWM **117,508 KB（约
    114.75 MiB）**。RSS 包含静态二进制 3.47 MB、allocator capacity/slack、
    SQLite 打开/读取历史、运行时与栈；逻辑估算与 RSS 的差额约 36.7 MiB，二者
    不可互相替代。以上均为 Python #112 原型（构建 1.7548 s、VmHWM 390,848 KB）
    之外的 Rust 离线实现观察值，不是生产 Rust 承诺。
- **查询延迟分布（ms；观测值，不用于通过/失败判定）**：

| 对比源 | min | p50 | p95 | p99 | max | mean | sum |
|---|---:|---:|---:|---:|---:|---:|---:|
| #108 baseline probe（单次观测，52 条） | 0.1110 | 3.3726 | 3.6089 | 5.5473 | 5.5473 | 3.2177 | 167.3190 |
| Python #112 archived（单次观测，52 条） | 0.0019 | 0.0780 | 0.7226 | 0.7681 | 0.7681 | 0.1706 | 8.8727 |
| Rust #113 首次执行（52 条） | 0.000090 | 0.006102 | 0.018795 | 0.022763 | 0.022763 | 0.006700 | 0.349000 |
| Rust #113 每查询 repeat 均值（52 条 × 100 次） | 0.000091 | 0.001545 | 0.005839 | 0.007913 | 0.007913 | 0.002300 | 0.119800 |
| Rust #113 全部 repeat 样本（5,200 样本） | 0.000080 | 0.001563 | 0.005751 | 0.007844 | 0.017011 | 0.002300 | 11.977900 |

说明：baseline/Python 是各自单独运行（不同进程/时间）的单次观测；Rust 是同一
进程内首次执行与 100 次重复计时；三者环境/实现语言不同，只能作为量级对照，
不是生产 warm-server 或 SLO 对比。Rust work 分布与 #112 完全一致：
`postings_entries_accessed` p50=21/max=339，`total_postings_reads` p50=161/
p95=4096/max=4096，`candidate_rows_accessed` max=21，`exact_matches_seen`
max=21；详见归档 results 的 `rust_113_work` 与逐条 `queries`。

### 52 条逐项对照表（候选身份/顺序/三态/工作量）

完整 entries 身份字段（含 container/lang/kind/scheme）和 work 各字段在
`docs/data/symbol-substring-trigram-rust-xnu-f6217f8.results.json` 的 `queries`
数组逐条保存；下表给出每条查询的三态、Top-K 恢复与 Rust 工作量摘要。

| id | subset | query | oracle total/TopK | baseline outcome/entries/recovered | Python outcome/entries/recovered | Rust outcome/entries/recovered | Rust driver/total/probes/eq/cand/exact |
|---|---|---|---:|---|---|---|---|
| no_hit_ascii_1 | base36 | `zzz_no_such_symbol_9f3a1c` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |
| no_hit_ascii_2 | base36 | `qzxv_never_identifier_111` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |
| no_hit_ascii_3 | base36 | `__OPENXREF_NO_HIT_7B2D__` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |
| no_hit_unicode_1 | base36 | `不存在的符号查询_111` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |
| high_thread | base36 | `thread` | 6150/20 | budget_exhausted / 6 / 6 | truncated / 20 / 20 | truncated / 20 / 20 | 83/1852/1644/125/21/21 |
| high_read | base36 | `read` | 7547/20 | budget_exhausted / 8 / 8 | truncated / 20 / 20 | truncated / 20 / 20 | 59/896/778/59/21/21 |
| high_err | base36 | `err` | 7082/20 | budget_exhausted / 4 / 4 | truncated / 20 / 20 | truncated / 20 / 20 | 21/21/0/0/21/21 |
| high_underscore_t | base36 | `_t` | 24593/20 | budget_exhausted / 9 / 9 | unsupported / 0 / 0 | unsupported / 0 / 0 | 0/0/0/0/0/0 |
| high_buf | base36 | `buf` | 6074/20 | budget_exhausted / 0 / 0 | truncated / 20 / 20 | truncated / 20 / 20 | 21/21/0/0/21/21 |
| lex_early_0005pct | base36 | `ACTLR_EL1_USAT_MASK` | 1/1 | budget_exhausted / 1 / 1 | complete / 1 / 1 | complete / 1 / 1 | 9/457/401/47/1/1 |
| lex_early_01pct | base36 | `AIO_write` | 1/1 | budget_exhausted / 1 / 1 | complete / 1 / 1 | complete / 1 / 1 | 5/161/141/15/1/1 |
| lex_early_1pct | base36 | `BSM_ERRNO_EPROCLIM` | 1/1 | budget_exhausted / 1 / 1 | complete / 1 / 1 | complete / 1 / 1 | 24/399/337/38/1/1 |
| lex_boundary_inside_4096 | base36 | `BSM_F_SETLK_REMOTE` | 1/1 | budget_exhausted / 1 / 1 | complete / 1 / 1 | complete / 1 / 1 | 23/1059/926/110/1/1 |
| lex_boundary_outside_4097 | base36 | `BSM_F_SETOWN` | 1/1 | budget_exhausted / 0 / 0 | complete / 1 / 1 | complete / 1 / 1 | 35/496/414/47/1/1 |
| lex_mid_25pct | base36 | `coal_list` | 4/4 | budget_exhausted / 0 / 0 | partial / 4 / 4 | partial / 4 / 4 | 339/4096/3399/358/4/4 |
| anchor_key_len | base36 | `key_len` | 71/20 | budget_exhausted / 0 / 0 | truncated / 20 / 20 | truncated / 20 / 20 | 119/2381/2074/188/21/21 |
| lex_mid_50pct | base36 | `key_larval_lifetime` | 1/1 | budget_exhausted / 0 / 0 | complete / 1 / 1 | complete / 1 / 1 | 39/660/567/54/1/1 |
| lex_mid_55pct | base36 | `mach_syscall_name_table` | 4/4 | budget_exhausted / 0 / 0 | partial / 4 / 4 | partial / 4 / 4 | 218/4096/3576/302/4/4 |
| lex_late_75pct | base36 | `recordCrash` | 1/1 | budget_exhausted / 0 / 0 | complete / 1 / 1 | complete / 1 / 1 | 2/89/78/9/1/1 |
| lex_late_95pct | base36 | `uuidsz` | 3/3 | budget_exhausted / 0 / 0 | complete / 3 / 3 | complete / 3 / 3 | 17/270/230/23/3/3 |
| lex_late_98pct | base36 | `vp_zerocopy` | 1/1 | budget_exhausted / 0 / 0 | complete / 1 / 1 | complete / 1 / 1 | 49/633/521/63/1/1 |
| lex_late_9999pct | base36 | `~safe_allocation` | 2/2 | budget_exhausted / 0 / 0 | complete / 2 / 2 | complete / 2 / 2 | 2/318/290/26/2/2 |
| mid_KOBJECT_RDESC | base36 | `KOBJECT_RDESC` | 1/1 | budget_exhausted / 0 / 0 | complete / 1 / 1 | complete / 1 / 1 | 8/436/384/44/1/1 |
| mid_RNO_EP | base36 | `RNO_EP` | 12/12 | budget_exhausted / 12 / 12 | complete / 12 / 12 | complete / 12 / 12 | 77/973/796/100/12/12 |
| mid_JECT_R | base36 | `JECT_R` | 11/11 | budget_exhausted / 0 / 0 | partial / 8 / 8 | partial / 8 / 8 | 139/4096/3586/371/9/8 |
| mid_ordCra | base36 | `ordCra` | 1/1 | budget_exhausted / 0 / 0 | complete / 1 / 1 | complete / 1 / 1 | 2/32/26/4/1/1 |
| mid_lock | base36 | `_lock` | 2078/20 | budget_exhausted / 0 / 0 | truncated / 20 / 20 | truncated / 20 / 20 | 60/1216/1074/82/21/21 |
| end_EPROCLIM | base36 | `EPROCLIM` | 2/2 | budget_exhausted / 1 / 1 | complete / 2 / 2 | complete / 2 / 2 | 24/348/292/32/2/2 |
| medium_syscall | base36 | `syscall` | 233/20 | budget_exhausted / 0 / 0 | truncated / 20 / 20 | truncated / 20 / 20 | 36/1271/1136/99/21/21 |
| medium_dispatch | base36 | `dispatch` | 181/20 | budget_exhausted / 0 / 0 | truncated / 20 / 20 | truncated / 20 / 20 | 102/2545/2234/209/21/21 |
| medium_wql | base36 | `wql` | 72/20 | budget_exhausted / 0 / 0 | truncated / 20 / 20 | truncated / 20 / 20 | 21/21/0/0/21/21 |
| dense_early_SET | base36 | `SET` | 1314/20 | truncated / 20 / 20 | truncated / 20 / 20 | truncated / 20 / 20 | 21/21/0/0/21/21 |
| dense_early_MAX | base36 | `MAX` | 1844/20 | truncated / 20 / 20 | truncated / 20 / 20 | truncated / 20 / 20 | 21/21/0/0/21/21 |
| dense_early_underscore_S | base36 | `_S` | 9969/20 | truncated / 20 / 20 | unsupported / 0 / 0 | unsupported / 0 / 0 | 0/0/0/0/0/0 |
| dense_early_underscore_T | base36 | `_T` | 5780/20 | truncated / 20 / 20 | unsupported / 0 / 0 | unsupported / 0 / 0 | 0/0/0/0/0/0 |
| partial_k_PAGE | base36 | `PAGE` | 765/20 | budget_exhausted / 20 / 20 | truncated / 20 / 20 | truncated / 20 / 20 | 22/278/234/22/21/21 |
| holdout_short_ab | holdout16 | `ab` | 6774/20 | budget_exhausted / 6 / 6 | unsupported / 0 / 0 | unsupported / 0 / 0 | 0/0/0/0/0/0 |
| holdout_short_e_acute | holdout16 | `é` | 0/0 | budget_exhausted / 0 / 0 | unsupported / 0 / 0 | unsupported / 0 / 0 | 0/0/0/0/0/0 |
| holdout_short_underscore_x | holdout16 | `_x` | 839/20 | budget_exhausted / 0 / 0 | unsupported / 0 / 0 | unsupported / 0 / 0 | 0/0/0/0/0/0 |
| holdout_boundary_zhong | holdout16 | `中` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |
| holdout_literal_plus_operator | holdout16 | `operator+` | 6/6 | budget_exhausted / 0 / 0 | complete / 6 / 6 | complete / 6 / 6 | 6/434/392/36/6/6 |
| holdout_literal_star_void | holdout16 | `void*` | 1/1 | budget_exhausted / 0 / 0 | complete / 1 / 1 | complete / 1 / 1 | 1/19/16/2/1/1 |
| holdout_literal_underscore | holdout16 | `a_b` | 145/20 | budget_exhausted / 0 / 0 | truncated / 20 / 20 | truncated / 20 / 20 | 21/21/0/0/21/21 |
| holdout_literal_percent_no_hit | holdout16 | `a%b` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |
| holdout_nfc | holdout16 | `café` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |
| holdout_nfd | holdout16 | `cafe\u0301` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |
| holdout_false_candidate_abcde | holdout16 | `abcde` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 4/22/15/3/0/0 |
| holdout_sparse_proc_lock | holdout16 | `proc_lock` | 10/10 | budget_exhausted / 0 / 0 | partial / 3 / 3 | partial / 3 / 3 | 223/4096/3600/273/3/3 |
| holdout_sparse_task_create | holdout16 | `task_create` | 6/6 | budget_exhausted / 0 / 0 | partial / 0 / 0 | partial / 0 / 0 | 217/4096/3578/301/0/0 |
| holdout_high_error | holdout16 | `error` | 4089/20 | budget_exhausted / 4 / 4 | truncated / 20 / 20 | truncated / 20 / 20 | 58/1139/1002/79/21/21 |
| holdout_high_result | holdout16 | `result` | 1726/20 | budget_exhausted / 0 / 0 | truncated / 20 / 20 | truncated / 20 / 20 | 34/1032/922/76/21/21 |
| holdout_no_hit_absent_gram | holdout16 | `holdout_absent_qzxv_trigram` | 0/0 | budget_exhausted / 0 / 0 | complete / 0 / 0 | complete / 0 / 0 | 0/0/0/0/0/0 |

## 一键复跑与依据

前置：固定 commit XNU clean checkout、固定只读 XNU 索引（同 generation
`gen-1797987372992`，或按 #111 文档从该 commit 构建）、已验收 #108 probe
（`symbol_substring_probe`）、Python 3.8+。Rust 探针可用静态 musl target 构建后
复制到计算云，避免云上无 cargo 工具链。

```bash
# 1) 本地 Rust 测试（模块单测 + 真实 Git A/B 集成测试）
cargo test --locked -p xref-index --lib symbol_trigram_offline
cargo test --locked -p xref-index --test symbol_substring_trigram

# 2) 本地 harness 负控
python3 tools/test_bench_symbol_substring_trigram_rust.py -v

# 3) 构建离线 Rust 探针（本票实际使用静态 musl）
cargo build --locked --release --target x86_64-unknown-linux-musl \
  -p xref-index --example symbol_substring_trigram_probe

# 4) 在固定 XNU 快照上运行对照 harness（--out 必须是新目录）
python3 ~/openxref-bench/bench-symbol-substring-trigram-rust.py \
  --corpus ~/decompile/xnu \
  --index ~/openxref-bench/symbol-substring-recall-111-final2/index \
  --snapshot gen-1797987372992 \
  --rust-probe ~/openxref-bench/symbol_substring_trigram_probe-113-final \
  --baseline-probe ~/openxref/bin/symbol_substring_probe-111-final \
  --baseline-queries ~/openxref-bench/symbol-substring-recall-queries.json \
  --holdout-queries ~/openxref-bench/symbol-substring-trigram-holdout-queries.json \
  --python-results ~/openxref-bench/symbol-substring-trigram-xnu-f6217f8.results.json \
  --recall-results ~/openxref-bench/symbol-substring-recall-xnu-f6217f8.results.json \
  --repeats 100 \
  --out ~/openxref-bench/symbol-substring-trigram-rust-113-final
# exit 0; status=success; 52/52 三源验证一致；baseline 52/52 & #111 36/36 归档一致；
# Rust/Python 52/52 payload+work 相等；persistent_sidecar_written=false
```

本次归档依据：manifest/results 中记录 `rust_113_probe` 命令、probe 输出
SHA-256 `d3af2ec962b69cf140926daba97ccbac61ea2ca5d50a4602bd71665d31b65bb1`、
二进制 SHA-256 `19f49974ef770832692ead71653d95f5b75bb45b69d3b0efe8b110afbfb0829a`、
Python #112 归档 SHA-256 `fb9563ba7748d3607f6b22a6a22cd2443cf1e63c3b849d2085fdefd553e63ec3`、
#111 归档 SHA-256 `f8c626aaac65593d8140272f8d5027ab76f5b7aa3c0b0f3eddb0721657e21785`。

## 结论与边界（仅据本测量）

1. **可行性与收益**：在同一固定 XNU 399,018 symbols 快照和 52 条冻结查询上，
   Rust 离线 in-memory trigram 索引从只读 generation 构建总耗时约 **0.75 s**、
   进程峰值 RSS **117,508 KB（约 114.75 MiB）**、逻辑结构估算约 78.0 MiB；
   不写任何持久 sidecar。结果与 #112 Python 原型逐项完全一致：supported
   Top-K 恢复 **355/371（95.69%）**（#108 基线 99/371），收回基线漏掉的
   **256/272**；Rust 首次查询 p50 6.1 µs / 重复 p50 1.56 µs（观测值，非生产
   SLO），显著低于本样本 #108 probe 的 p50 3.37 ms。测量支持“Rust 内存索引
   在 399k symbols 规模上可行，值得作为独立后续设计输入”。
2. **不划算/需谨慎的条件**：
   - 总 postings 读取硬预算 4096 下仍有 **5 条 supported partial**（其中
     `task_create` 为 partial 空 entries、oracle 有 6 命中；`proc_lock` 3/10、
     `JECT_R` 8/11）；若直接替换 #108，需先解决预算/算法取舍或保留回退；
   - 6 条 <3 字节短查询在原型中 unsupported，而 #108 基线会返回 55 个观测
     条目；本票不迁移短查询、不实现拼接路由，产品需单独决定短查询语义；
   - 进程 RSS 比结构逻辑估算高约 36.7 MiB（二进制/allocator/SQLite 历史等）；
     若上生产还需评估常驻内存、增量/重建、并发、sidecar 冷启动与快照 GC；
     本票没有写持久 sidecar，因此**不能据此直接判定持久 sidecar 划算与否**，
     实测只说明 in-memory 构建和查询成本较低、结果与 Python 一致；
   - Rust 首次查询含冷路径波动（p99 22.8 µs），所有延迟/内存是单机单进程观测，
     不能外推 AOSP 或作为 SLO。
3. **结论**：Rust 离线探针证明了有界、快照绑定、无持久 sidecar 的内存候选
   索引可行且与 #112 逐项一致；但固定总读预算下的 partial、短查询现状、生产
   内存/增量维护成本仍需独立决策。**本票不扩到生产**，是否进入持久 sidecar
   切片需另立票基于本测量继续评估。

## 限制

- 单一固定公开 XNU L1 heuristic 快照、52 条固定查询；不是随机总体估计，不外推
  AOSP/其他仓库。
- Rust 静态二进制由本地 WSL musl 工具链构建（rustc 1.99.1）后在计算云只读
  运行；基线和 Python 延迟来自各自运行记录，环境/时间不同，只作量级观察。
- 进程 RSS 由 `/proc/self/status` VmRSS/VmHWM 读取，包含二进制/allocator/
  SQLite 打开历史；逻辑大小是显式结构估算，不含 allocator metadata/对齐 slack、
  SQLite 缓冲、栈；二者分开报告。
- 无持久 sidecar 输出；不修改生产 schema/索引格式/默认路径/服务/API/Web/发布；
  未做并发、多进程、增量重建、压缩或 AOSP 规模测试。
