# 固定快照短符号子串离线路由对照（#115）

本文件记录 #115 的**离线验证入口对照**：在同一固定公开 XNU 快照上，把符号名
字面子串查询按 **UTF-8 字节长度** 互斥分流：

- UTF-8 字节数 `<3` 且为有效查询（非空、≤4096 bytes、无 NUL）→ 既有 #108 有界
  SQLite cursor 路径；
- UTF-8 字节数 `≥3` → 既有 #113 离线内存三字节 gram 原型路径。

**边界**：#115 只做离线验证入口和实际冻结 52 条对照；不改生产搜索、HTTP/Web、
正式 schema、索引发布、持久旁路或预算数值；不推进持久化；不实现/不声称
baseline+prototype 结果合并或跨后端重试。此前算术预期 410/471 **不是通过门槛
或既有实测**——本票实际运行冻结 52 条并与固定 oracle、原 #108/#113 输出逐项对拍，
得到实测结果（见下）。不扩至 AOSP/生产。

可复跑工具与产物：

- 离线路由模块：`crates/xref-index/src/symbol_substring_offline_router.rs`
- 路由探针：`crates/xref-index/examples/symbol_substring_offline_router_probe.rs`
- 集成测试：`crates/xref-index/tests/symbol_substring_offline_router.rs`
- 对照 harness：`tools/bench-symbol-substring-trigram-routing.py`
- harness 负控测试：`tools/test_bench_symbol_substring_trigram_routing.py`
- 固定查询集：`tools/symbol-substring-recall-queries.json`（#111 36 条原序）+
  `tools/symbol-substring-trigram-holdout-queries.json`（#112 16 条冻结留出）
- 归档结构化结果：
  - `docs/data/symbol-substring-routing-xnu-f6217f8.manifest.json`
  - `docs/data/symbol-substring-routing-xnu-f6217f8.results.json`

## 路由契约、身份与互斥性

- **同一固定快照**：`OfflineSubstringRouter::open_generation(index_dir, generation)`
  只接受索引目录和显式 generation，同时绑定两个已有后端：
  - #108 `Searcher::open_generation`（既有有界 SQLite cursor 路径）；
  - #113 `OfflineTrigramIndex::open_generation`（内存三字节 gram 原型；
    `total_postings_reads=4096` 硬上限含 driver+二分探测+最终相等确认，
    candidate 另限 4096）。
  构造时核对两个后端的 `snapshot_id`、canonical `database_path` 与 generation
  一致，不一致 typed `BackendSnapshotMismatch`/`BackendDatabasePathMismatch`；
  不接受外部符号表或另一快照。
- **共享输入校验**：pin 不匹配先 typed `SnapshotMismatch`（不触碰任何后端）；
  空字符串、>4096 UTF-8 bytes、含 NUL 沿用 #108 的 `InvalidSubstring` 消息合同，
  在任何后端调用前拒绝。
- **互斥分流**：有效 `<3` bytes → 只调一次 #108；有效 `≥3` bytes → 只调一次
  #113；结果不合并；某后端 partial/错误直接原样返回，**不偷偷用另一后端重试/
  回退**。`OfflineSubstringRouteResult` 带 `backend`（`baseline_108_short` /
  `prototype_113_long`）、`snapshot_id`、`baseline_108` 或 `prototype_113`
  的原始 page（同时只有一个 `Some`）；短路径保留原 #108
  `complete/truncated/budget_exhausted` 与 work 字段，长路径保留原 #113
  `complete/truncated/partial/unsupported`、`partial_reason` 与 work 字段。
- **后端调用计数**：router 用计数器记录 short/long 调用次数；probe 逐条记录
  `calls_before/calls_after`（包含 1 次首次 + `repeats` 次计时调用）。冻结 52 条
  实际为 6 条短路 ×101 = 606 次 #108、46 条长路 ×101 = 4,646 次 #113，
  `cross_backend_call_delta_total=0`；短路只递增 #108、长路只递增 #113；错 pin/
  非法输入不递增任何后端。

## 两真实 Git 代集成测试与边界

`cargo test --locked -p xref-index --test symbol_substring_offline_router` →
**1 passed**：构造两个真实 Git commit/generation 的索引，注入确定符号覆盖：

- 2/3 UTF-8 字节边界：`ab`/`du`/`é`（2 bytes）走 #108；`abc`/`中`（3 bytes）/
  `café`/`cafe\u0301`/`dup`/`match_long` 走 #113；
- Unicode 1 字符/3 字节 `中`（3 bytes）走 #113 并精确命中；NFC/NFD 区分；
- 同名不同 ID：两代分别注入同名的两个不同 symbol_id，短/长路径均不合并并按
  `(name UTF-8 bytes, id)` 排序；
- K+1：2 字节 `ab` 短路 #108 `truncated` 20 条；长查询 #113 `truncated` 20 条；
- 预算截断/不完整：`zq`（2 bytes）短路 #108 `budget_exhausted` 空 entries；
  600 个稠密假候选使 `vwxyz`（5 bytes）长路 #113 `partial` 空 entries，
  `partial_reason=postings_budget_exhausted`，不吞 partial、不重试短路；
- 错 pin（空/其他 generation）typed `SnapshotMismatch`，前后端计数不变；
  空/NUL/4097-byte 输入 typed `InvalidSubstring`，计数不变；
- 每个路由结果与独立打开的 #108/#113 原始 backend page 逐项相等（outcome、
  entries 身份与顺序、work 全部字段）；每查询 `backend_call_counts` 增量恰为
  `(1,0)` 或 `(0,1)`（短/长互斥，无交叉调用）；
- 两代 A/B 符号隔离：A 只命中 A 独有符号、B 只命中 B 独有符号，同名不同代 ID
  不串。

`cargo test --locked -p xref-index --lib symbol_substring_offline_router` →
**1 passed**（共享非法输入合同消息/后端标签）；`python3 tools/test_bench_symbol_substring_trigram_routing.py -v`
→ **3 passed**（冻结查询集/顺序；router probe 顶层身份/模式/预算/计数负控；
route entry 校验对错误 backend/非互斥调用/短路径 outcome/work 偏离/长路径 work
偏离/跨调用核对）。#113/#114/#108 既有测试继续通过；CI package job 新增该
harness 测试步骤。

## 固定 XNU 52 条实际运行与分流前后对照

固定只读 XNU 索引同 #111–#114：commit
`f6217f891ac0bb64f3d375211650a4c1ff8ca1ea` 的 generation
`gen-1797987372992`（399,018 symbols，manifest SHA `90155df7…`，sqlite SHA
`8e957754…` / 909,811,712 bytes）；快照指纹前后一致
（`snapshot_read_only_verified=true`）。三个探针二进制均由干净提交
`a13c963244efcc12550b04e00b0bab25244bf505`（dirty=false）构建：

- #108 baseline probe SHA-256 `cfea59aa978abf0422e57db460e58d5d05f9bb4d28e9d400b6593c4d33236467`；
- #113 prototype probe SHA-256 `0afaa813218c3359c09018521b99a8694c39fbb909dfb3e2699b936a52d31392`；
- #115 offline router probe SHA-256 `536443ec7d9a66a5159dd0e9c45f32b1670ed2d2d1701747bf1943e1bee4968c`。

同一冻结 52 条（36 基线 +16 留出，order SHA `239d17ad…`）实际结果：

| 指标 | 分流前 #108-only（52 条） | 分流前 #113-only（52 条） | 分流后 offline router（52 条实际） |
|---|---:|---:|---:|
| outcome / status 计数（不混用后端命名） | budget_exhausted 48 / truncated 4 | complete 26 / partial 5 / truncated 15 / unsupported 6 | short_108: budget_exhausted 4 / truncated 2；long_113: complete 26 / partial 5 / truncated 15 |
| 返回条目数合计 | 154 | 355 | 410（short_108 55 + long_113 355，分列记录） |
| 恢复 oracle Top-K | 154/471 | 355/471（supported 355 / 371） | 410/471（short 55/100 + long 355/371） |
| 短查询（<3 bytes）处理 | 全部 52 条都走 #108（含 6 条短查询） | 6 条短查询 `unsupported`（零访问） | 6 条短路 `baseline_108_short`：55 entries；46 条长路 `prototype_113_long`：355 entries |
| 部分空 / budget_exhausted 空（其中 oracle 有命中） | 35（24） | 1（1） | short budget_exhausted 空 2（1）；long partial 空 1（1） |
| 验证全部一致 | true | true | true |
| 后端调用/互斥 | - | - | #108 606 次 / #113 4,646 次（每查询 101 次×：6 short + 46 long）；cross delta=0 |

说明：

- **实际分流后**：52 条中 6 条 `<3` bytes 全部选 `baseline_108_short`，46 条
  `>=3` bytes 全部选 `prototype_113_long`；短路原 #108 逐项一致
  （`short_108_equals_original_all=true`），长路原 #113 逐项一致且 partial 原样
  保留（`long_113_equals_original_all_and_preserves_partial=true`）；所有 52 条
  独立 oracle 验证一致；结果没有合并/跨后端调用（`cross_backend_call_delta_total=0`）。
- **实际测得路由 Top-K = 410/471（约 87.05%）**：短 6 条经 #108 返回 55 个
  Top-K 身份（oracle 短查询 Top-K 共 100）；长 46 条经 #113 恢复 355/371。
  410/471 是本次实际运行与 oracle 对拍的输出，不是预设门槛；它仍保留短路径
  预算不完整（4 条 `budget_exhausted`，其中 2 条空 entries，1 条空但有 oracle
  命中）与长路径 5 条 partial（其中 `task_create` 空 entries、有 6 个 oracle
  命中），不做状态合并或重试。
- **不把状态混淆**：短路 `budget_exhausted` 保持 #108 命名；长路 `partial`/
  `partial_reason` 保持 #113 命名；两者工作计数分列，不相加。

| id | subset | query | UTF-8 bytes | backend | outcome | partial_reason | entries | oracle TopK | recovered | oracle total | 选中后端实际 work |
|---|---|---|---:|---|---|---|---:|---:|---:|---:|---|
| no_hit_ascii_1 | base36 | `zzz_no_such_symbol_9f3a1c` | 25 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |
| no_hit_ascii_2 | base36 | `qzxv_never_identifier_111` | 25 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |
| no_hit_ascii_3 | base36 | `__OPENXREF_NO_HIT_7B2D__` | 24 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |
| no_hit_unicode_1 | base36 | `不存在的符号查询_111` | 28 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |
| high_thread | base36 | `thread` | 6 | prototype_113_long | truncated | - | 20 | 20 | 20 | 6,150 | drv=83 total=1852 probes=1644 cand=21 exact=21 |
| high_read | base36 | `read` | 4 | prototype_113_long | truncated | - | 20 | 20 | 20 | 7,547 | drv=59 total=896 probes=778 cand=21 exact=21 |
| high_err | base36 | `err` | 3 | prototype_113_long | truncated | - | 20 | 20 | 20 | 7,082 | drv=21 total=21 probes=0 cand=21 exact=21 |
| high_underscore_t | base36 | `_t` | 2 | baseline_108_short | budget_exhausted | - | 9 | 20 | 9 | 24,593 | rows=4096 vm_steps=40966 matches=9 |
| high_buf | base36 | `buf` | 3 | prototype_113_long | truncated | - | 20 | 20 | 20 | 6,074 | drv=21 total=21 probes=0 cand=21 exact=21 |
| lex_early_0005pct | base36 | `ACTLR_EL1_USAT_MASK` | 19 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=9 total=457 probes=401 cand=1 exact=1 |
| lex_early_01pct | base36 | `AIO_write` | 9 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=5 total=161 probes=141 cand=1 exact=1 |
| lex_early_1pct | base36 | `BSM_ERRNO_EPROCLIM` | 18 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=24 total=399 probes=337 cand=1 exact=1 |
| lex_boundary_inside_4096 | base36 | `BSM_F_SETLK_REMOTE` | 18 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=23 total=1059 probes=926 cand=1 exact=1 |
| lex_boundary_outside_4097 | base36 | `BSM_F_SETOWN` | 12 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=35 total=496 probes=414 cand=1 exact=1 |
| lex_mid_25pct | base36 | `coal_list` | 9 | prototype_113_long | partial | postings_budget_exhausted | 4 | 4 | 4 | 4 | drv=339 total=4096 probes=3399 cand=4 exact=4 |
| anchor_key_len | base36 | `key_len` | 7 | prototype_113_long | truncated | - | 20 | 20 | 20 | 71 | drv=119 total=2381 probes=2074 cand=21 exact=21 |
| lex_mid_50pct | base36 | `key_larval_lifetime` | 19 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=39 total=660 probes=567 cand=1 exact=1 |
| lex_mid_55pct | base36 | `mach_syscall_name_table` | 23 | prototype_113_long | partial | postings_budget_exhausted | 4 | 4 | 4 | 4 | drv=218 total=4096 probes=3576 cand=4 exact=4 |
| lex_late_75pct | base36 | `recordCrash` | 11 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=2 total=89 probes=78 cand=1 exact=1 |
| lex_late_95pct | base36 | `uuidsz` | 6 | prototype_113_long | complete | - | 3 | 3 | 3 | 3 | drv=17 total=270 probes=230 cand=3 exact=3 |
| lex_late_98pct | base36 | `vp_zerocopy` | 11 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=49 total=633 probes=521 cand=1 exact=1 |
| lex_late_9999pct | base36 | `~safe_allocation` | 16 | prototype_113_long | complete | - | 2 | 2 | 2 | 2 | drv=2 total=318 probes=290 cand=2 exact=2 |
| mid_KOBJECT_RDESC | base36 | `KOBJECT_RDESC` | 13 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=8 total=436 probes=384 cand=1 exact=1 |
| mid_RNO_EP | base36 | `RNO_EP` | 6 | prototype_113_long | complete | - | 12 | 12 | 12 | 12 | drv=77 total=973 probes=796 cand=12 exact=12 |
| mid_JECT_R | base36 | `JECT_R` | 6 | prototype_113_long | partial | postings_budget_exhausted | 8 | 11 | 8 | 11 | drv=139 total=4096 probes=3586 cand=9 exact=8 |
| mid_ordCra | base36 | `ordCra` | 6 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=2 total=32 probes=26 cand=1 exact=1 |
| mid_lock | base36 | `_lock` | 5 | prototype_113_long | truncated | - | 20 | 20 | 20 | 2,078 | drv=60 total=1216 probes=1074 cand=21 exact=21 |
| end_EPROCLIM | base36 | `EPROCLIM` | 8 | prototype_113_long | complete | - | 2 | 2 | 2 | 2 | drv=24 total=348 probes=292 cand=2 exact=2 |
| medium_syscall | base36 | `syscall` | 7 | prototype_113_long | truncated | - | 20 | 20 | 20 | 233 | drv=36 total=1271 probes=1136 cand=21 exact=21 |
| medium_dispatch | base36 | `dispatch` | 8 | prototype_113_long | truncated | - | 20 | 20 | 20 | 181 | drv=102 total=2545 probes=2234 cand=21 exact=21 |
| medium_wql | base36 | `wql` | 3 | prototype_113_long | truncated | - | 20 | 20 | 20 | 72 | drv=21 total=21 probes=0 cand=21 exact=21 |
| dense_early_SET | base36 | `SET` | 3 | prototype_113_long | truncated | - | 20 | 20 | 20 | 1,314 | drv=21 total=21 probes=0 cand=21 exact=21 |
| dense_early_MAX | base36 | `MAX` | 3 | prototype_113_long | truncated | - | 20 | 20 | 20 | 1,844 | drv=21 total=21 probes=0 cand=21 exact=21 |
| dense_early_underscore_S | base36 | `_S` | 2 | baseline_108_short | truncated | - | 20 | 20 | 20 | 9,969 | rows=148 vm_steps=1486 matches=21 |
| dense_early_underscore_T | base36 | `_T` | 2 | baseline_108_short | truncated | - | 20 | 20 | 20 | 5,780 | rows=168 vm_steps=1686 matches=21 |
| partial_k_PAGE | base36 | `PAGE` | 4 | prototype_113_long | truncated | - | 20 | 20 | 20 | 765 | drv=22 total=278 probes=234 cand=21 exact=21 |
| holdout_short_ab | holdout16 | `ab` | 2 | baseline_108_short | budget_exhausted | - | 6 | 20 | 6 | 6,774 | rows=4096 vm_steps=40966 matches=6 |
| holdout_short_e_acute | holdout16 | `é` | 2 | baseline_108_short | budget_exhausted | - | 0 | 0 | 0 | 0 | rows=4096 vm_steps=40966 matches=0 |
| holdout_short_underscore_x | holdout16 | `_x` | 2 | baseline_108_short | budget_exhausted | - | 0 | 20 | 0 | 839 | rows=4096 vm_steps=40966 matches=0 |
| holdout_boundary_zhong | holdout16 | `中` | 3 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |
| holdout_literal_plus_operator | holdout16 | `operator+` | 9 | prototype_113_long | complete | - | 6 | 6 | 6 | 6 | drv=6 total=434 probes=392 cand=6 exact=6 |
| holdout_literal_star_void | holdout16 | `void*` | 5 | prototype_113_long | complete | - | 1 | 1 | 1 | 1 | drv=1 total=19 probes=16 cand=1 exact=1 |
| holdout_literal_underscore | holdout16 | `a_b` | 3 | prototype_113_long | truncated | - | 20 | 20 | 20 | 145 | drv=21 total=21 probes=0 cand=21 exact=21 |
| holdout_literal_percent_no_hit | holdout16 | `a%b` | 3 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |
| holdout_nfc | holdout16 | `café` | 5 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |
| holdout_nfd | holdout16 | `cafe\u0301` | 6 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |
| holdout_false_candidate_abcde | holdout16 | `abcde` | 5 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=4 total=22 probes=15 cand=0 exact=0 |
| holdout_sparse_proc_lock | holdout16 | `proc_lock` | 9 | prototype_113_long | partial | postings_budget_exhausted | 3 | 10 | 3 | 10 | drv=223 total=4096 probes=3600 cand=3 exact=3 |
| holdout_sparse_task_create | holdout16 | `task_create` | 11 | prototype_113_long | partial | postings_budget_exhausted | 0 | 6 | 0 | 6 | drv=217 total=4096 probes=3578 cand=0 exact=0 |
| holdout_high_error | holdout16 | `error` | 5 | prototype_113_long | truncated | - | 20 | 20 | 20 | 4,089 | drv=58 total=1139 probes=1002 cand=21 exact=21 |
| holdout_high_result | holdout16 | `result` | 6 | prototype_113_long | truncated | - | 20 | 20 | 20 | 1,726 | drv=34 total=1032 probes=922 cand=21 exact=21 |
| holdout_no_hit_absent_gram | holdout16 | `holdout_absent_qzxv_trigram` | 27 | prototype_113_long | complete | - | 0 | 0 | 0 | 0 | drv=0 total=0 probes=0 cand=0 exact=0 |

### 工作计数（按后端分列，不相加）

| 短路 #108（6 条） 字段 | min | p50 | p95 | max | mean | sum |
|---|---:|---:|---:|---:|---:|---:|
| scan_budget | 4,096 | 4,096 | 4,096 | 4,096 | 4,096.00 | 24,576 |
| scanned_rows | 148 | 4,096 | 4,096 | 4,096 | 2,783.33 | 16,700 |
| matches_seen | 0 | 6 | 21 | 21 | 9.50 | 57 |
| entries_returned | 0 | 6 | 20 | 20 | 9.17 | 55 |
| cursor_probes | 1 | 1 | 1 | 1 | 1.00 | 6 |
| sqlite_vm_steps | 1,486 | 40,966 | 40,966 | 40,966 | 27,839.33 | 167,036 |

| 长路 #113（46 条） 字段 | min | p50 | p95 | max | mean | sum |
|---|---:|---:|---:|---:|---:|---:|
| postings_entries_accessed（driver） | 0 | 21 | 218 | 339 | 47.00 | 2,162 |
| total_postings_reads（硬上限 4096） | 0 | 318 | 4,096 | 4,096 | 870.04 | 40,022 |
| postings_membership_probes | 0 | 290 | 3,578 | 3,600 | 753.54 | 34,663 |
| postings_membership_equality_reads | 0 | 26 | 302 | 371 | 69.50 | 3,197 |
| gram_membership_checks | 0 | 26 | 303 | 372 | 69.67 | 3,205 |
| candidate_rows_accessed | 0 | 2 | 21 | 21 | 8.07 | 371 |
| exact_matches_seen | 0 | 2 | 21 | 21 | 8.04 | 370 |
| entries_returned | 0 | 2 | 20 | 20 | 7.72 | 355 |
| distinct_query_trigrams | 1 | 5 | 23 | 26 | 8.09 | 372 |

### 初始化成本与峰值内存

| 项目 | 数值 / 说明 |
|---|---|
| #108 fresh probe wall（s） | 0.2274 |
| #108 独立 init/RSS | accepted probe 报告无 standalone 字段；router init 中 baseline open = 47.420 ms，RSS after baseline = 18,216 KB（VmHWM 19,332 KB） |
| #113 fresh probe wall（s） | 0.7892 |
| #113 prototype build（ms） | total 647.165（open_searcher 0.759 + load_symbols 204.809 + sort 153.462 + fingerprint 178.797 + build_postings 106.354） |
| #113 prototype memory | RSS after build 116,432 KB；peak VmHWM 117,196 KB；逻辑估算 81,834,820 B（78.04 MiB） |
| router fresh probe wall（s，含 52×101 查询） | 2.2235 |
| router init（ms） | outer 708.776；内部 total 708.773 = baseline #108 47.420 + prototype #113 661.185（prototype_build 661.183） |
| router 进程内存阶段（KB） | before 1,008 → after baseline 18,216（VmHWM 19,332）→ after prototype 131,952（VmHWM 132,184）→ after queries 135,052（VmHWM peak 135,052，约 131.89 MiB） |
| router 查询延迟观测（ms） | short #108 first p50 3.366322 / repeat mean p50 3.316928；long #113 first p50 0.007473 / repeat mean p50 0.002092（repeats=100，观察值） |

说明：

- 探针二进制同一环境观测：Linux `5.4.0-148-generic` x86_64，AMD EPYC 7763
  64-Core（Python CPU 256 / Rust available_parallelism 64），RAM 528,179,952 KB；
  Python 3.8.10；起始 load average `[12.74, 12.71, 12.77]`（Python harness）/
  `[12.78, 12.72, 12.78]`（router probe）；未 drop OS cache；`repeats=100`。
- 分流前：fresh #108 probe 全 52 条 = 154/471 Top-K，outcome
  budget_exhausted 48 / truncated 4，部分空 35（其中 24 oracle 有命中）；
  fresh #113 prototype 全 52 条 = 355/471（supported 355/371），outcome
  complete 26 / truncated 15 / partial 5 / unsupported 6，部分空 1（有命中）；
  两者工作量/状态见归档。
- 分流后：router 实际运行 Top-K 410/471；短路 6 条 Top-K 55、长路 46 条
  Top-K 355；短路首/重复查询延迟 p50 约 3.37 ms/3.32 ms（沿用 #108 SQLite
  cursor 路径），长路首/重复 p50 约 0.0075 ms/0.0021 ms（#113 内存原型），
  均仅观察、非 SLO；router 进程墙钟 2.2235 s 包含全部 52 条 ×101 次计时查询
  （短路 606 次 #108 调用主导耗时）。
- 初始化/内存：fresh #113 prototype 构建 total 647.17 ms，峰值 RSS
  117,196 KB；router 同时绑定两个后端 total init 708.78 ms（baseline open
  47.42 ms + prototype 661.18 ms），RSS 从 baseline 后 18,216 KB 到 prototype
  后 131,952 KB，峰值 135,052 KB——因为 baseline Searcher 快照数据常驻与 prototype
  索引并存，routing 初始化/内存高于纯 #113 单独运行（约 +62 ms init、+17.9 MiB
  peak RSS 观察）；#108 独立 probe 报告无 standalone RSS 字段，baseline 打开成本
  由 router init 分列。结构逻辑估算仍为 81,834,820 B（78.04 MiB），与进程 RSS
  分开。
- **结论（仅据本测量）**：离线路由按 UTF-8 字节数确实实现了一个可验证的互斥
  组合入口：短路保持 #108 原始状态/身份/工作计数，长路保持 #113 原始状态/
  身份/工作计数并保留 partial，无合并/重试，实际运行冻结 52 条得到
  **410/471** Top-K（短 55/100 + 长 355/371）。代价是 router 同时初始化/驻留
  两个后端（init ~708.8 ms、peak RSS ~135.1 MiB，高于纯 #113 的 647.2 ms /
  117.2 MiB）；短查询仍继承 #108 预算截断（4 条 budget_exhausted/2 条空），
  长查询仍有 5 条 partial（含 1 条空）——本票只证明离线路由契约与实测分布，
  **不推进持久化或生产接入，不宣称 AOSP 检全/SLO**；410/471 不是生产路由
  已上线或已测的证据。

## 一键复跑

```bash
# 单元/集成/harness 测试
cargo test --locked -p xref-index --lib symbol_substring_offline_router
cargo test --locked -p xref-index --test symbol_substring_offline_router
python3 tools/test_bench_symbol_substring_trigram_routing.py -v

# 构建三个静态 musl 探针（本票二进制来自干净 a13c963）
cargo build --locked --release --target x86_64-unknown-linux-musl \
  -p xref-index --example symbol_substring_offline_router_probe \
  --example symbol_substring_probe --example symbol_substring_trigram_probe

# 同一固定 XNU 快照 fresh-process 运行三探针 + oracle 对拍（--out 需树外新目录）
python3 ~/openxref-bench/bench-symbol-substring-trigram-routing.py \
  --corpus ~/decompile/xnu \
  --index ~/openxref-bench/symbol-substring-recall-111-final2/index \
  --snapshot gen-1797987372992 \
  --router-probe ~/openxref-bench/symbol_substring_offline_router_probe \
  --baseline-probe ~/openxref-bench/symbol_substring_probe \
  --prototype-probe ~/openxref-bench/symbol_substring_trigram_probe \
  --baseline-queries ~/openxref-bench/symbol-substring-recall-queries.json \
  --holdout-queries ~/openxref-bench/symbol-substring-trigram-holdout-queries.json \
  --repeats 100 \
  --out ~/openxref-bench/symbol-substring-routing-115-final3
# exit 0; status=success; 52/52 oracle/routing validation consistent;
# short 6 -> #108 only (606 calls with repeats), long 46 -> #113 only (4646 calls)
```

## 限制

- 单一固定公开 XNU L1 heuristic 快照、52 条固定查询；不是随机总体，不外推
  AOSP/其他仓库。
- 仅离线 validation-only 入口：不改生产搜索/HTTP/Web/schema/index format/
  发布/默认预算/短查询策略，不做持久化 sidecar。
- #108 探针报告无独立 RSS/初始化字段；baseline 打开阶段成本/RSS 由 router
  init 分列；三个探针是 fresh process 但单机单进程观测，未 drop page cache，
  无 SLO/更快通过条件；router 进程墙钟包含大量重复查询，不代表单次查询成本。
- 410/471 是本次冻结样本的实际路由输出；短查询仍有 4 条 budget_exhausted
  （2 条空，其中 1 条 oracle 有命中），长查询仍有 5 条 partial（1 条空），
  不把算术预期当门槛，不合并/重试/隐藏这些不完整状态。
