# 符号名子串 4,096 行预算覆盖率基线（#111）

本文件记录 #108 固定快照符号名子串查询在固定真实大索引上的离线覆盖率
基线：**只回答“4,096 行预算漏掉了哪些真实符号查询”**，不改索引格式、
运行时、API、Web 或产品默认预算，不做新候选算法，不把全量 oracle 接入任何
服务。可复跑离线工具为 `tools/bench-symbol-substring-recall.py`（探针示例
`crates/xref-index/examples/symbol_substring_probe.rs`，测试
`tools/test_bench_symbol_substring_recall.py`，固定查询集
`tools/symbol-substring-recall-queries.json`）。

归档结构化结果：

- `docs/data/symbol-substring-recall-xnu-f6217f8.manifest.json`
- `docs/data/symbol-substring-recall-xnu-f6217f8.results.json`

## 固定语料、构建与索引身份

- 语料：公开仓 `https://github.com/apple-oss-distributions/xnu.git` 的固定
  commit `f6217f891ac0bb64f3d375211650a4c1ff8ca1ea`（revision subject
  `xnu-12377.1.9`），沿用 #32 已有固定 XNU checkout；要求 `git rev-parse HEAD`
  精确匹配、`git status --porcelain --untracked-files=all` 为空、tracked
  文件数 **5,698**、内容总字节 **81,118,870**、语料摘要 sha256
  `2cff3857b1315618e4b3860e0875e4fba8901a452a943ecd55182c30189b472a`
  （算法：#32 同款 `path_utf8 + NUL + sha256(file_bytes)_hex + LF`）。
- OpenXref binary：commit `1900462043f5174bc66df99b4eeabf70ac87a557`
  （`dirty=false`），version `0.1.0`，index format `22`，binary SHA-256
  `ff8345498af973959c7b29a34f5a119526d18478da4ce681a12aac6c259e8b3f`
  （Linux `x86_64-unknown-linux-musl` release 构建）。
- 探针：`cargo build --release --locked -p xref-index --example symbol_substring_probe`
  的离线示例 binary SHA-256
  `589e1dabc4afca4c35ecd4b212c09361a5b52748e04c53dc0b30a786e5fa58a8`；
  探针输出 `probe.json` SHA-256
  `07cc3bdaf5660536f8b92ae6f90f98e85b4fb0b58340925d4060c3ef8c6e4119`。
  探针只通过公开 `Searcher::open_generation` 只读打开固定 generation，调用
  已验收 #108 `Searcher::symbol_name_substring_top_k(snapshot, query, Some(20))`，
  不改预算、不读/写 CURRENT、不修改索引。
- 固定查询集：`tools/symbol-substring-recall-queries.json`，SHA-256
  `97900604147c24f26aa1c9ffb346602695626350cd4a90988499bff0d7a3c0a0`；
  36 个固定字面查询（见下节）。
- 索引产物：fresh 输出目录构建，`RAYON_NUM_THREADS=4`，命令
  `xref index <xnu-corpus> -o <fresh-index-dir> --json`，wall
  `171.1326 s`（`elapsed_ms=171125`，exit 0，`noop=false`）；生成
  generation `gen-1797987372992`，format `22`，extractor `43`，
  manifest SHA-256
  `90155df7006f586f6d5e50e0db57770d15c4cc06067cecb1a6519cb7bd2c33a0`，
  `index.sqlite` SHA-256
  `8e9577543e12641544a352acbaf7328ba14eb331ca0ff7e9531b5bcd41cbef3a`，
  `index.sqlite` 大小 `909,811,712` bytes，索引目录总大小
  `1,604,243,107` bytes。
- 实际 SQLite 计数（只读 `SELECT COUNT(*)`）：files `5,683`、**symbols
  `399,018`**（≥100,000 要求满足，manifest `symbols=399018` 与 SQLite 一致）、
  refs `2,215,111`。
- 快照只读：oracle 使用 Python `sqlite3` `mode=ro` + `PRAGMA query_only=ON`，
  探针用 `Searcher::open_generation`；测量前后分别核对 `CURRENT`、
  `manifest.json`、`index.sqlite` SHA-256 完全一致
  （`snapshot_read_only_verified=true`）。
- 构建与测量环境（仅记录，非 SLO）：计算云 `10.227.192.155`，Linux
  `5.4.0-148-generic` x86_64，AMD EPYC 7763 64-Core（`cpu_count=256`），
  RAM `528,179,952 KB`，Python `3.8.10`，起始 load average
  `[12.27, 12.11, 12.25]`，未 drop OS page cache，单进程顺序测量。
- 计时（仅观察、不作过线条件）：索引构建 wall `171.1326 s`；探针进程 wall
  `0.1693 s`；#108 库调用 per-query elapsed `0.1194–7.5604 ms`（mean
  `3.0741 ms`）。这是单进程单机观测，不是 warm-server/SLO 延迟结论。

## 固定查询集与选择规则（防挑样）

查询集完整随结果提交（`tools/symbol-substring-recall-queries.json`），
`selection_rule.version=1`、`frozen_before_108_results=true`，规则摘要：

- 仅依据固定 commit 与独立 symbol table 分布（按 UTF-8 name 字节 + symbol_id
  排序后的 1-based 序位）选定，不按 #108 输出删改用例；最终 36 个查询全部保留
  （包括无命中/稀疏/高频/中频/中间命中/末尾命中/字典序早中末位/预算边界/
  K 饱和/满 K 但预算耗尽）。
- 4 个固定 `no_hit_*` token（3 ASCII + 1 Unicode），由独立 oracle 验证为 0
  命中。
- 10 个 `high_frequency`（`thread`/`read`/`err`/`_t`/`buf`/`_S`/`_T`/`SET`/
  `MAX`/`_lock`）：oracle 命中 ≥1000；其中 `thread/read/err/_t` 首命中在
  budget 内但前 4096 行命中稀疏，`_S/_T/SET/MAX` 在预算内出现 ≥K+1 个命中，
  `buf` 首命中在第 7900 行（预算外；预算内命中数为 0）。
- 5 个 `medium_frequency`（`key_len`/`syscall`/`dispatch`/`wql`/`PAGE`），
  4 个 `sparse` 等 lexicographic 锚点完整名称（`ACTLR_EL1_USAT_MASK` 第200行、
  `AIO_write` 第400行、`BSM_ERRNO_EPROCLIM` 第3991行、`BSM_F_SETLK_REMOTE`
  第4096行、`BSM_F_SETOWN` 第4097行、`coal_list`、`key_larval_lifetime`、
  `mach_syscall_name_table`、`recordCrash`、`uuidsz`、`vp_zerocopy`、
  `~safe_allocation` 等）。
- 中间/末尾命中：`KOBJECT_RDESC`、`RNO_EP`、`JECT_R`、`ordCra`、`_lock`
  （stem 中间/后缀混合）、`EPROCLIM`（后缀）等；每个声明 tag 都由独立 oracle
  facts 审计，未知或与事实不符的 tag 会使 harness 失败。
- 明确未基于 #108 返回结果删除任何不利/稀疏/空结果用例；`complete` 在该
  399,018 行快照上不可达（见下节）。

## 对拍口径与独立 oracle

- 固定 `K=20`，生产扫描预算保持 `MAX_SYMBOL_SUBSTRING_SCAN_ROWS=4096` 不变；
  #108 实际返回来自离线探针调用，不是 HTTP 服务。
- 独立离线 oracle：Python 只读读取全部 `symbols` 行（`SELECT id,name,scheme,
  kind,lang,container FROM symbols`），按 **UTF-8 name 字节升序 + symbol_id
  升序** 在 Python 中排序，对原始 name bytes 做字面 `bytes.find(query.encode())`
  子串匹配；不调用 #108、不使用 SQL `LIKE`、不做 trim/casefold/Unicode 归一化。
- 每个查询逐项记录：oracle 总行数 `total_symbols`、oracle 总命中数、
  `matches_within_scan_budget`（前 4096 行内命中数）、
  `k_plus_1_match_ordinal`（第 K+1 个命中的 1-based 序位/无则 null）、
  **首命中序位**（1-based，无命中为 `null`）、oracle Top-K（前 20 个身份/
  顺序）、#108 实际 outcome/Top-K/work、独立推导的期望终态/期望 entries/
  期望 `scanned_rows` 与 `matches_seen`、实际与期望逐项是否一致、
  **预算内漏召回数**（`budget_in_scope_missed_count`：独立期望的预算内 entries
  中未出现在实际返回的身份数；一致结果必须为 0）、oracle Top-K 未返回数
  （`missed_oracle_top_k_count`，大型语料上主要由预算截断导致 Top-K 落在
  4096 行外）、未进入 K 限制页的总匹配（`oracle_matches_beyond_k_page` =
  `max(0, oracle_total_matches - len(actual_top_k))`）、Top-K 之外匹配
  （`oracle_matches_beyond_top_k` = `max(0, oracle_total_matches - len(oracle_top_k))`，
  本来就不应进入 K 页，不是预算漏召回）、`scanned_rows`、`matches_seen`、
  `entries_returned`、`cursor_probes`、`sqlite_vm_steps`。
- **验证器独立推导期望值（不依赖实际返回）**：`expected_query_result`
  仅使用 oracle 的 `total_symbols`、`matches_within_scan_budget`、
  `k_plus_1_match_ordinal` 与 `top_k` 推导：
  - 若第 K+1 个 oracle 命中序位 ≤ 4096：期望 `truncated`，entries=oracle
    Top-K 前 20，`scanned_rows`=该 K+1 序位，`matches_seen=21`；
  - 否则若 `total_symbols < 4096`：期望 `complete`，entries=全部 oracle 匹配，
    `scanned_rows=total_symbols`，`matches_seen=oracle_total_matches`；
  - 否则（`total_symbols >= 4096` 且 4096 行内无第 K+1 命中）：期望
    `budget_exhausted`，entries=oracle 前
    `min(20, matches_within_scan_budget)` 项，`scanned_rows=4096`，
    `matches_seen=min(20, matches_within_scan_budget)`。
  验证器同时严格比较 outcome、entries 身份与顺序、`scanned_rows`、
  `matches_seen`、`entries_returned`、`cursor_probes`、`scan_budget`、
  `algorithm`。**空 entries 只有在 `matches_within_scan_budget == 0` 时才可能
  一致；若预算内本应返回若干身份而实际返回更少/为空，判为
  `in-budget recall miss` 且 `comparison.consistent=false`（不是预算局限），
  harness 非零退出。** 错顺序/合并身份/错误终态/未知 outcome/异常
  `complete+scanned_rows=4096` 都返回结构化 issues 字符串而不是 TypeError。
  **`budget_exhausted` 空结果在预算内命中数为 0 时是合法 partial 状态，验证器
  不会把它当作 no-match，同时 oracle 会明确记录预算外真实匹配。**
- 负对照与测试：`python3 tools/test_bench_symbol_substring_recall.py -v`
  **9 passed**：
  - 真 **4096 行**表（4095 filler + 第 4096 行命中）正负对照：期望
    `budget_exhausted` 1 条；返回空+`matches_seen=0` 被判预算内漏召回
    （`budget_in_scope_missed_count=1`、`consistent=false`），不是合法的预算
    局限；**4097 行**表（4096 filler + 第 4097 行命中）证明 oracle 识别预算外
    漏命中（`missed_oracle_top_k_count=1`、`partial_empty_with_oracle_matches`），
    K+1 恰在第 4096 行则按 #108 优先级期望 `truncated`（`scanned_rows=4096`）；
  - 合成 partial 表（预算内 5 条 + Top-K 之外 15 条）证明
    `budget_in_scope_missed_count=0` 与 `missed_oracle_top_k_count=15` /
    `oracle_matches_beyond_k_page=15` / `oracle_matches_beyond_top_k=0` 分开
    统计；少返回 1 条预算内匹配立即判失败；
  - 25 个同名不同 ID 的合成表证明 oracle 按 UTF-8 name + ID 保留全部身份不
    合并；替换/重复/乱序项/未知 outcome/错 work 计数（`cursor_probes`、
    `entries_returned`、`scanned_rows`、`matches_seen`）均实际失败；
  - `complete + scanned_rows=4096` 返回结构化 issues（无 TypeError）；
  - 查询集契约测试验证 36 个固定查询、必需 tag 覆盖、每个 tag 与 oracle
    事实审计一致（错/未知 tag 失败）；`complete` 空结果与 `budget_exhausted`
    空结果在 summary 中分开计，部分空结果比例按分母/分子实算。

## 实测结果（固定 XNU f6217f8，399,018 symbols，K=20，预算 4096）

### 汇总

| 指标 | 实测 |
|---|---:|
| 固定查询数 | 36 |
| 对拍一致（身份/顺序/work） | 36 / 36（`all_validation_consistent=true`，0 不一致） |
| outcome `complete` | 0（该快照 >4096 行，单游标预算下 `complete` 不可达；不等于“无匹配”） |
| outcome `truncated` | 4（全部为预算内 ≥K+1 命中） |
| outcome `budget_exhausted` | 32（11 个 entries 非空、21 个 entries 为空） |
| `budget_exhausted` + entries 非空 | 11 |
| `budget_exhausted` + entries 为空（标称“空结果”） | 21 |
| 其中 oracle 实际有命中的部分空结果 | **17 / 21 = 80.95%**（`partial_empty_real_match_fraction=0.8095238…`） |
| 其中 oracle 确实 0 命中的空结果 | 4（仅 4 个固定 `no_hit_*`） |
| **预算内漏召回**（预算内本应返回却没返回） | **0**（`budget_in_scope_missed_total=0`；`queries_with_budget_in_scope_misses=[]`） |
| 漏掉 ≥1 个 oracle Top-K 候选的查询数 | 22 / 36 |
| oracle Top-K 未返回候选总数（预算截断导致 Top-20 页未覆盖） | 204（`missed_oracle_top_k_total`） |
| Top-K 之外匹配（本来就不在 Top-20 页内，**不是预算漏召回**） | 73,453（`oracle_matches_beyond_top_k_total`） |
| 未进入实际 K 页的总匹配（= 204 + 73,453） | 73,657（`oracle_matches_beyond_k_page_total`；oracle 总命中 73,801，实际返回 144 条） |
| `scanned_rows`（全部查询） | min 104 / max 4096 / mean 3666.36 / sum 131,989 |
| `sqlite_vm_steps`（全部查询） | min 1046 / max 40966 / mean 36669.61 / sum 1,320,106 |
| `budget_exhausted` 查询 work | 全部 `scanned_rows=4096`、`cursor_probes=1`、`sqlite_vm_steps=40966` |
| 探针 per-query elapsed（观察） | min 0.1194 / max 7.5604 / mean 3.0741 ms |

关键读数：

- **4 个 `truncated`**（`dense_early_SET/MAX/_S/_T`）：在预算内读到 K+1=21
  个匹配即停止，返回的 20 个身份/顺序与 oracle Top-K 完全一致，
  `missed_oracle_top_k_count=0`；`scanned_rows` 分别为 104/497/148/168，
  `sqlite_vm_steps` 分别为 1046/4976/1486/1686。
- **边界 4096/4097**：`lex_boundary_inside_4096`（`BSM_F_SETLK_REMOTE`，首命中
  第 4096 行）返回 1 条但仍是 `budget_exhausted`（不是 complete）；
  `lex_boundary_outside_4097`（`BSM_F_SETOWN`，首命中第 4097 行）返回空
  `budget_exhausted`，漏掉 1 个 oracle Top-K 候选。
- **满 K 但仍是部分结果**：`partial_k_PAGE`（`PAGE`）返回 20 条 =
  oracle Top-K（`missed_oracle_top_k_count=0`），但因第 21 个命中在预算外，
  outcome 仍为 `budget_exhausted`（oracle 总命中 765）；不能从“有 20 条”推断
  complete。
- **高/中频与中间/末尾也漏，但预算内命中均已正确返回**：`high_thread`
  仅在预算内看到 6 条（oracle 6150），返回这 6 条（`budget_in_scope_missed=0`），
  漏 14 个 Top-K（都在 4096 行外）；`high_buf` 首命中在第 **7900** 行
  （预算外，预算内命中数 **0**），所以返回空 `budget_exhausted` 是合法 partial，
  漏全部 20 个 Top-K（均为预算外候选，不是预算内漏召回）；`_lock` 预算内 0 条
  / oracle 2078；`key_len` oracle 71 条首命中 71094；`syscall`/`dispatch`/`wql`
  均返回空 `budget_exhausted`，各漏全部 20 个 Top-K；所有 `lex_mid`/`lex_late`
  查询必然 miss（全在预算外）；`mid_RNO_EP`（12 条全在预算内）等少数 early
  anchor 完整返回。
- **空结果绝大多数不是“无匹配”**：21 个 budget_exhausted 空结果中 17 个
  （80.95%）oracle 实际有 1–6074 个匹配（全部在预算外，预算内命中数均为 0，
  故不是预算内漏召回）；仅 4 个 `no_hit_*` token 真 0 命中，但它们在 399,018
  行快照上同样因预算限制返回 `budget_exhausted` 而非 `complete`——大索引上
  不能把 API 空结果直接当“查无此符号”。
- **术语口径**：`oracle_matches_beyond_k_page`（73,657）= 未进入 K 限制页的
  全部匹配 = `missed_oracle_top_k_count`（204，Top-20 身份被预算截断挡在
  4096 行外）+ `oracle_matches_beyond_top_k`（73,453，本来就在 Top-20 之外、
  永远不应进入 K 页）。**73,657 不是“预算漏召回”总数；预算内漏召回在所有
  一致结果里严格为 0（`budget_in_scope_missed_count=0`）。**

### 逐查询表

字段：`oracle_total` 为 oracle 全量匹配数，`first` 为首命中 1-based 序位
（— 表示 0 命中），`in_budget` 为写在预算 4096 行内的 oracle 匹配数，
`missed_topk` 为 oracle Top-K 未返回候选数（预算截断导致 Top-20 页未覆盖），
`beyond_k_page` 为未进入实际 K 页的总匹配
（`max(0, oracle_total - actual entries)` = Top-K 之外匹配 + `missed_topk`），
`scanned`/`vm_steps` 为 #108 `work` 实测。**逐查询
`budget_in_scope_missed_count` 全部为 0（预算内命中均按独立期望返回）**；
`beyond_topk = beyond_k_page - missed_topk`（Top-K 之外，本来就不该返回）。

| query id | 字面查询 | outcome | actual entries | oracle_total | first | in_budget | missed_topk | beyond_k_page | scanned | vm_steps |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| no_hit_ascii_1 | `zzz_no_such_symbol_9f3a1c` | budget_exhausted | 0 | 0 | — | 0 | 0 | 0 | 4096 | 40966 |
| no_hit_ascii_2 | `qzxv_never_identifier_111` | budget_exhausted | 0 | 0 | — | 0 | 0 | 0 | 4096 | 40966 |
| no_hit_ascii_3 | `__OPENXREF_NO_HIT_7B2D__` | budget_exhausted | 0 | 0 | — | 0 | 0 | 0 | 4096 | 40966 |
| no_hit_unicode_1 | `不存在的符号查询_111` | budget_exhausted | 0 | 0 | — | 0 | 0 | 0 | 4096 | 40966 |
| high_thread | `thread` | budget_exhausted | 6 | 6150 | 361 | 6 | 14 | 6144 | 4096 | 40966 |
| high_read | `read` | budget_exhausted | 8 | 7547 | 361 | 8 | 12 | 7539 | 4096 | 40966 |
| high_err | `err` | budget_exhausted | 4 | 7082 | 379 | 4 | 16 | 7078 | 4096 | 40966 |
| high_underscore_t | `_t` | budget_exhausted | 9 | 24593 | 361 | 9 | 11 | 24584 | 4096 | 40966 |
| high_buf | `buf` | budget_exhausted | 0 | 6074 | 7900 | 0 | 20 | 6074 | 4096 | 40966 |
| lex_early_0005pct | `ACTLR_EL1_USAT_MASK` | budget_exhausted | 1 | 1 | 200 | 1 | 0 | 0 | 4096 | 40966 |
| lex_early_01pct | `AIO_write` | budget_exhausted | 1 | 1 | 400 | 1 | 0 | 0 | 4096 | 40966 |
| lex_early_1pct | `BSM_ERRNO_EPROCLIM` | budget_exhausted | 1 | 1 | 3991 | 1 | 0 | 0 | 4096 | 40966 |
| lex_boundary_inside_4096 | `BSM_F_SETLK_REMOTE` | budget_exhausted | 1 | 1 | 4096 | 1 | 0 | 0 | 4096 | 40966 |
| lex_boundary_outside_4097 | `BSM_F_SETOWN` | budget_exhausted | 0 | 1 | 4097 | 0 | 1 | 1 | 4096 | 40966 |
| lex_mid_25pct | `coal_list` | budget_exhausted | 0 | 4 | 99753 | 0 | 4 | 4 | 4096 | 40966 |
| anchor_key_len | `key_len` | budget_exhausted | 0 | 71 | 71094 | 0 | 20 | 71 | 4096 | 40966 |
| lex_mid_50pct | `key_larval_lifetime` | budget_exhausted | 0 | 1 | 199492 | 0 | 1 | 1 | 4096 | 40966 |
| lex_mid_55pct | `mach_syscall_name_table` | budget_exhausted | 0 | 4 | 219458 | 0 | 4 | 4 | 4096 | 40966 |
| lex_late_75pct | `recordCrash` | budget_exhausted | 0 | 1 | 299264 | 0 | 1 | 1 | 4096 | 40966 |
| lex_late_95pct | `uuidsz` | budget_exhausted | 0 | 3 | 379068 | 0 | 3 | 3 | 4096 | 40966 |
| lex_late_98pct | `vp_zerocopy` | budget_exhausted | 0 | 1 | 391038 | 0 | 1 | 1 | 4096 | 40966 |
| lex_late_9999pct | `~safe_allocation` | budget_exhausted | 0 | 2 | 399017 | 0 | 2 | 2 | 4096 | 40966 |
| mid_KOBJECT_RDESC | `KOBJECT_RDESC` | budget_exhausted | 0 | 1 | 19951 | 0 | 1 | 1 | 4096 | 40966 |
| mid_RNO_EP | `RNO_EP` | budget_exhausted | 12 | 12 | 3987 | 12 | 0 | 0 | 4096 | 40966 |
| mid_JECT_R | `JECT_R` | budget_exhausted | 0 | 11 | 8690 | 0 | 11 | 11 | 4096 | 40966 |
| mid_ordCra | `ordCra` | budget_exhausted | 0 | 1 | 299264 | 0 | 1 | 1 | 4096 | 40966 |
| mid_lock | `_lock` | budget_exhausted | 0 | 2078 | 32036 | 0 | 20 | 2078 | 4096 | 40966 |
| end_EPROCLIM | `EPROCLIM` | budget_exhausted | 1 | 2 | 3991 | 1 | 1 | 1 | 4096 | 40966 |
| medium_syscall | `syscall` | budget_exhausted | 0 | 233 | 55472 | 0 | 20 | 233 | 4096 | 40966 |
| medium_dispatch | `dispatch` | budget_exhausted | 0 | 181 | 44884 | 0 | 20 | 181 | 4096 | 40966 |
| medium_wql | `wql` | budget_exhausted | 0 | 72 | 60730 | 0 | 20 | 72 | 4096 | 40966 |
| dense_early_SET | `SET` | truncated | 20 | 1314 | 21 | 266 | 0 | 1294 | 104 | 1046 |
| dense_early_MAX | `MAX` | truncated | 20 | 1844 | 26 | 106 | 0 | 1824 | 497 | 4976 |
| dense_early_underscore_S | `_S` | truncated | 20 | 9969 | 16 | 848 | 0 | 9949 | 148 | 1486 |
| dense_early_underscore_T | `_T` | truncated | 20 | 5780 | 16 | 355 | 0 | 5760 | 168 | 1686 |
| partial_k_PAGE | `PAGE` | budget_exhausted | 20 | 765 | 186 | 20 | 0 | 745 | 4096 | 40966 |

## 短结论与下一片建议

1. **#108 实现与独立 oracle 的独立期望完全一致（本样本 36/36 identity/
   order/outcome/scanned_rows/matches_seen/work 校验通过，`budget_in_scope_missed_total=0`），
   没有发现预算内漏召回；问题确实是固定 4096 行单游标预算的覆盖边界。**
2. 在这份 399,018 符号真实索引上，32/36 查询为 `budget_exhausted`，22/36 至少
   漏掉 1 个 oracle Top-K 候选：合计 204 个 Top-K 身份因预算截断未进入返回页
   （这些 Top-K 身份全部位于 4096 行外；预算内漏召回为 0）；另有 73,453 个
   匹配本来就在 Top-20 之外，因此“未进入 K 页的总匹配”为 204 + 73,453 =
   73,657，不应把 73,657 整体称为预算漏召回。21 个预算耗尽空结果里 17 个
   （**80.95%**）实际有预算外匹配，高频词 `thread`/`read`/`err`/`_t` 在预算内
   返回了全部预算内命中但各漏 11–16 个预算外 Top-K，`buf` 首命中在第 7900 行
   （预算内 0 命中）故合法返回空 partial 并漏 20 个预算外 Top-K。只有 4 个
   预算内出现 K+1 命中的稠密早位查询得到 `truncated`；大于 4096 行的快照上
   不会得到 `complete`（包括无命中查询也是 `budget_exhausted` 空结果）。
3. 因此，**当前固定预算只能提供“有界部分结果”，不能在大索引上声称完整性
   或无匹配**；#109/#110 将 `budget_exhausted` 空结果明确显示为“仍可能有匹配”
   是必要的。
4. 仅据本测量，下一片应二选一并由后续票单独决定：**（A）明确接受当前 4096
   行/单游标局限**并保持诚实 partial 文案；或**（B）单独评估候选加速索引**
   （必须另立设计/基准票，不能在本票顺手改生产预算/接入全量 oracle）。在
   没有加速方案前，不建议仅调大固定预算来冒充大库全量覆盖。
5. **不外推到 AOSP 或其他仓库**：这是单一公开 XNU commit、固定 36 查询、
   L1 heuristic 索引上的离线观测，不是准确率、并发/SLO 或 AOSP 结论。

## 一键复跑与验证

从干净的交付 commit 构建当前 binary 与离线探针，在固定 XNU checkout 上运行
（使用全新 `--out` 目录；默认 fresh 构建索引；也可以 `--index` 复用已有只读
索引）：

```bash
# 固定语料（任选已有 #32 XNU clean checkout，须精确匹配 commit）
git clone https://github.com/apple-oss-distributions/xnu.git ~/decompile/xnu
git -C ~/decompile/xnu checkout --detach f6217f891ac0bb64f3d375211650a4c1ff8ca1ea

# 当前 commit 构建 CLI 与离线探针（这里示例 Linux musl；本地 native release 同理）
cargo build --release --locked -p xref-cli --target x86_64-unknown-linux-musl
cargo build --release --locked -p xref-index --example symbol_substring_probe \
  --target x86_64-unknown-linux-musl

# 一键离线测量（固定 K=20、预算不改、独立全量 oracle 对比、结构化结果）
XREF_BIN=target/x86_64-unknown-linux-musl/release/xref \
PROBE_BIN=target/x86_64-unknown-linux-musl/release/examples/symbol_substring_probe \
python3 tools/bench-symbol-substring-recall.py \
  --corpus ~/decompile/xnu \
  --binary "$XREF_BIN" \
  --probe "$PROBE_BIN" \
  --queries tools/symbol-substring-recall-queries.json \
  --out /tmp/symbol-substring-recall \
  --threads 4

# 归档身份/结果（本次归档路径）
# docs/data/symbol-substring-recall-xnu-f6217f8.manifest.json
# docs/data/symbol-substring-recall-xnu-f6217f8.results.json
```

负控与契约测试（CI package job 已加入同命令）：

```bash
python3 tools/test_bench_symbol_substring_recall.py -v
# 9 passed（真 4096/4097 行边界、预算内漏召回判失败、K+1 第4096行 truncated 优先、
# complete+scanned4096 结构化拒绝、预算内漏召回与 Top-K 之外分开统计、
# 同名不同 ID 不合并、validator negative controls、tag audit、summary 分母/分子）
```

本次实际在计算云执行的测量命令：

```bash
python3 ~/openxref-bench/bench-symbol-substring-recall.py \
  --corpus ~/decompile/xnu \
  --binary ~/openxref/bin/xref-111-final \
  --probe ~/openxref/bin/symbol_substring_probe-111-final \
  --queries ~/openxref-bench/symbol-substring-recall-queries.json \
  --out ~/openxref-bench/symbol-substring-recall-111-final2 \
  --threads 4
# status=success; manifest/results 见 docs/data/；36/36 独立期望校验一致、
# budget_in_scope_missed_total=0；既有 36 条用修复后的严格验证器也已复验通过
```

## 限制

- 单一固定 XNU 语料和单一固定 36 查询样本；不是随机采样、不是总体估计，
  不向 AOSP/其他仓库外推。
- L1 heuristic 索引，symbols 行是解析器派生的身份/行，不代表语义正确率；
  本票只衡量 #108 返回与独立字面 oracle 的覆盖差。
- `complete` 在该 399,018 行快照上不可达；合成负对照和独立单元测试覆盖边界
  逻辑，真实大索引仅出现 `truncated` 与 `budget_exhausted`。
- 计时为单进程、未 drop OS page cache 的观察值；不设 SLO 或过线条件，不宣称
  release 性能结论。
- 本票未改生产预算、索引格式、运行时、API、Web 或默认行为，未实现/接入任何
  候选加速算法或全量 oracle 服务。
