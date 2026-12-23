# 符号名子串 UTF-8 三字节 gram 显式离线旁路文件原型（#114）

本文件记录 #114 的**显式离线旁路文件原型**：把 #113 的 UTF-8 三字节 gram
候选 postings 持久化为独立的版本化离线文件，在固定 XNU 快照的同一 generation
上验证**重新打开**与**每次在内存重建**的往返一致性、身份绑定、损坏拒绝和
fresh-process 成本，测量“重开是否比每次重建值得”。

**边界**：只做离线旁路文件原型与往返验收。**不写正式索引树，不改正式
schema/`INDEX_FORMAT`、generation/发布/GC、服务/API/Web、默认搜索或 #108
短查询策略**；不做增量更新、持久化生命周期或上线。短查询仍为原型显式
`unsupported`，既有 #108 行为不变，不实现/不声称 baseline+prototype 拼接路由；
测量是单机观察，不是 AOSP 外推或生产 SLO。

可复跑工具与产物：

- 离线模块扩展：`crates/xref-index/src/symbol_trigram_offline.rs`
  （独立 sidecar 格式、流式有界解码、身份绑定、typed 拒绝、输出边界）
- sidecar 探针：`crates/xref-index/examples/symbol_substring_trigram_sidecar_probe.rs`
- 集成测试：`crates/xref-index/tests/symbol_substring_trigram_sidecar.rs`
  （含 A/B 跨根同名 generation 错配负控）
- 离线对照 harness：`tools/bench-symbol-substring-trigram-sidecar.py`
- harness 负控测试：`tools/test_bench_symbol_substring_trigram_sidecar.py`
- 固定查询集：`tools/symbol-substring-recall-queries.json`（#111 36 条原序）+
  `tools/symbol-substring-trigram-holdout-queries.json`（#112 16 条冻结留出）
- 归档结构化结果：
  - `docs/data/symbol-substring-trigram-sidecar-xnu-f6217f8.manifest.json`
  - `docs/data/symbol-substring-trigram-sidecar-xnu-f6217f8.results.json`

## 固定快照与绑定身份

- 语料/索引：#111/#112/#113 同一公开 XNU commit
  `f6217f891ac0bb64f3d375211650a4c1ff8ca1ea`（`xnu-12377.1.9`）的只读 generation
  `gen-1797987372992`（format 22，extractor 43，builder commit `1900462`
  dirty=false，manifest SHA-256 `90155df7…`，`index.sqlite` SHA-256
  `8e957754…` / 909,811,712 bytes，实际 399,018 symbols）。测量前后
  `CURRENT`/manifest/sqlite 指纹一致（`snapshot_read_only_verified=true`），
  索引树文件路径/大小逐项前后一致（4,328 个文件条目，
  `index_tree_paths_and_sizes_unchanged=true`）。
- **sidecar 绑定**（独立于代名的完整身份）：
  - 独立格式 magic/version：`OXTRSIDE` + format version `1` + flags `0`；
  - generation `snapshot_id=gen-1797987372992`；
  - **canonical 数据库路径**
    `/home/wangxiaojian3/openxref-bench/symbol-substring-recall-111-final2/index/generations/gen-1797987372992/index.sqlite`（同名 generation 在不同根下不是同一快照，路径必须以 canonical 形式匹配）；
  - `symbol_count=399018`；
  - `symbol_table_fingerprint=blake3:e14310341a1267bceaa9ca6c1ce50909c00960f6eeb595da7b2703e2b198cafa`（按 `(name UTF-8 字节, id)` 排序的 `(id,name,scheme,kind,lang,container)` 长度前缀编码）；
  - sidecar 在打开时重新加载固定快照的只读符号表，重算上述身份并**逐项**与
    sidecar 头部比对；调用方没有把 A 候选列表配 B 符号表的入口。
- **只读输入的硬化**：离线符号加载检验 manifest generation/format、SQLite
  `meta.generation`/`meta.format`、relationship schema 和 canonical 数据库路径
  后，用 `mode=ro&immutable=1` 只读打开 SQLite，避免普通 WAL 只读连接创建或
  更新索引树里的 `index.sqlite-shm/-wal`；harness 的独立 oracle 读取也使用
  immutable 只读连接。输入索引树、快照文件和 sidecar 均不修改。
- **路径别名防护（复审修复）**：SQLite URI 按平台构造——Unix 保留字面反斜杠
  并 percent-encode 为 `%5C`（绝不把普通文件名里的反斜杠替换成 `/` 去别名到
  另一嵌套目录），Windows 才按平台把分隔符转 `/`；连接建立后用
  `PRAGMA database_list` 取实际打开的 main 数据库文件，canonicalize 后必须
  等于绑定 canonical 路径，否则 typed `OpenedDatabaseMismatch` 拒绝。复审只改
  这条路径处理并加测试，未改查询/索引/测量样本；XNU 测量归档仍来自干净
  `b24bf87` 二进制，未重跑成本测量。
- 探针二进制：实现提交 `b24bf87dc7ce350e5eeda3bec7ed01c86e948496` 干净构建
  （`dirty=false`，version 0.1.0，index_format 22，静态 musl Linux x86_64，
  3,273,896 bytes，SHA-256
  `4031881dae3a5a5934106f287d288a6d705eb3b53b2a74f9e56d07696c20b4dd`）。
  最终交付 main SHA（追加文档/归档后的提交）见 issue #114 评论；测量归档数字
  来自该干净二进制。

## 显式 sidecar 格式 v1（原型专用，非生产格式）

- 头部（little-endian）：
  - magic 8 bytes `OXTRSIDE`；version `u32=1`；flags `u32=0`；
  - `snapshot_id`（长度前缀 UTF-8）；`database_path`（长度前缀 UTF-8）；
  - `symbol_count u64`；`symbol_table_fingerprint`（长度前缀 UTF-8）；
  - 9 个 `u64` 统计：`symbols_total`、`symbols_skipped_short_than_3_bytes`、
    `symbols_indexed_with_trigrams`、`raw_trigram_occurrences`、
    `duplicate_occurrences_removed_within_symbol`、`distinct_grams`、
    `postings_entries`、`min_postings_length`、`max_postings_length`
    （`mean_postings_length` 由 entries/distinct 安全推导，与 #113 同公式）。
- 载荷：按 gram **严格升序**输出 `distinct_grams` 项：gram 3 bytes +
  varint `u32` posting count + delta-varint `u32` **严格升序** ordinals
  （每个 ordinal < symbol_count，首项从 0 起算）。确定性输出，无哈希顺序。
- 尾部：32-byte blake3 校验和，覆盖全部头部+载荷；写入结束后原样追加。
- **有界流式解码**：`BufReader` 64 KiB 流式读取 + 边读边算 blake3；文件大小
  上限 1 GiB，字符串长度上限 64 KiB；posting count 限制在已由绑定符号表计算的
  `raw_trigram_occurrences` 和 remaining entries 内；每项 `Vec` capacity 受
  `symbol_count`/剩余 entries 限制；不把整个文件读入内存后再解析（无
  `fs::read` 整文件）。
- **损坏/不一致 typed 拒绝**（无降级、无空命中、不切 CURRENT、不隐式重建）：
  - 错误 magic/flags/字符串/UTF-8 → `SidecarFormat`；
  - version != 1 → `SidecarUnsupportedVersion`；
  - 截断/缺文件 → `SidecarTruncated` / `SidecarIo`；
  - 校验和不匹配 → `SidecarChecksumMismatch`；
  - 统计计数不一致、gram 非升序、ordinal 非升序/越界、重复 gram、声明
    distinct_grams/postings_entries/min/max 与实际不符、尾部多余字节 →
    `SidecarCorrupt`；
  - 错 generation → `SidecarSnapshotMismatch`；
  - 同名 generation 但不同 canonical 数据库根 → `SidecarDatabasePathMismatch`；
  - 符号表 count/fingerprint 不符 → `SidecarSymbolTableMismatch`。
- **输出边界**（复用 #113）：sidecar 和报告输出先经
  `validate_report_output_path`（必须在 canonical 索引树外、拒绝
  `CURRENT`/`index.sqlite`/`manifest.json` 任意位置、拒绝既有文件、解析
  `..`/符号链接）；创建用 `create_new`，绝不覆盖；只有树外新文件被创建。
- **错误不损坏/锁死输入**：sidecar 只读打开，失败后立即释放；内存版索引和
  合法 sidecar 在错误后仍可查询/重开；测试逐字节验证输入未变。

## 往返一致性与冻结 52 条对拍

52 条冻结查询（36 基线 + 16 留出，成员/顺序不变，combined order SHA-256
`239d17ad6a75996ddb2f27f203bcd3019c750887bcfe06f64bc465089d24fe3e`）在
同一只读 XNU generation 上分别以：

- `memory_113`：#113 归档的内存版 Rust 结果；
- `build_114`：fresh process 构建内存索引；写出确定性 sidecar 后查询；
- `open_114`：fresh process 打开同一 sidecar，完成只读符号表加载、流式解码、
  身份/校验和/计数/顺序校验后查询

逐项比较。结果：**52/52 三态、partial_reason、entries 身份与顺序、work 计数
逐项相等**（`roundtrip_all_queries_equal=true`，memory failures=0，roundtrip
failures=0）；3 组 fresh build 产物 sidecar 字节完全一致（每次 4,576,880
bytes，SHA-256 `9b0f01f48aa8cf4dd21b3af7596ec5eb3c78ba40d03eef265afcfeac4ea24a2b`，
blake3 `aae286a6e437c9681008b420d30c80dfb9486f66e37527319eb10206f61462e1`）；
3 次 fresh open 读取同一 sidecar 前后内容不变；跨 run 52 条结果全部一致；独立
oracle 验证全部一致（`validation.all_consistent=true`）。

| 指标 | memory_113 | build_114 | open_114 |
|---|---:|---:|---:|
| 查询数（冻结 36+16） | 52 | 52 | 52 |
| 三态计数 | complete 26 / truncated 15 / partial 5 / unsupported 6 | complete 26 / truncated 15 / partial 5 / unsupported 6 | complete 26 / truncated 15 / partial 5 / unsupported 6 |
| 返回条目数合计 | 355 | 355 | 355 |
| 恢复 oracle Top-K（总；supported 355/371） | 355（355 / 371） | 355（355 / 371） | 355（355 / 371） |
| partial 数（其中空 entries） | 5（1） | 5（1） | 5（1） |
| unsupported 数（均 <3 UTF-8 bytes） | 6 | 6 | 6 |
| 全部 oracle/结构验证一致 | true | true | true |
| 与 memory_113 逐项相等 | - | true | true |

短查询（6 条 <3 UTF-8 字节：`_t`/`_S`/`_T`/`ab`/`é`/`_x`）在 memory/build/open
全部保持显式 `unsupported`、零访问、不冒充无结果；5 条总 postings 读预算 partial
（含 `task_create` 空 entries、oracle 有 6 命中）在三种路径中完全一致；既有
#108 短查询返回 55 条观测身份仅保留在 #113 基线，本票不拼接、不迁移。

| id | query | UTF-8 bytes | oracle total | memory_113 | build_114 | open_114 |
|---|---|---:|---:|---|---|---|
| high_underscore_t | `_t` | 2 | 24593 | unsupported | unsupported | unsupported |
| dense_early_underscore_S | `_S` | 2 | 9969 | unsupported | unsupported | unsupported |
| dense_early_underscore_T | `_T` | 2 | 5780 | unsupported | unsupported | unsupported |
| holdout_short_ab | `ab` | 2 | 6774 | unsupported | unsupported | unsupported |
| holdout_short_e_acute | `é` | 2 | 0 | unsupported | unsupported | unsupported |
| holdout_short_underscore_x | `_x` | 2 | 839 | unsupported | unsupported | unsupported |

| id | subset | query | oracle total/TopK | memory=build=open outcome | entries | recovered | driver/total/probes/eq/cand/exact |
|---|---|---|---:|---|---:|---:|---|
| no_hit_ascii_1 | base36 | `zzz_no_such_symbol_9f3a1c` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |
| no_hit_ascii_2 | base36 | `qzxv_never_identifier_111` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |
| no_hit_ascii_3 | base36 | `__OPENXREF_NO_HIT_7B2D__` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |
| no_hit_unicode_1 | base36 | `不存在的符号查询_111` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |
| high_thread | base36 | `thread` | 6150/20 | truncated | 20 | 20 | 83/1852/1644/125/21/21 |
| high_read | base36 | `read` | 7547/20 | truncated | 20 | 20 | 59/896/778/59/21/21 |
| high_err | base36 | `err` | 7082/20 | truncated | 20 | 20 | 21/21/0/0/21/21 |
| high_underscore_t | base36 | `_t` | 24593/20 | unsupported | 0 | 0 | 0/0/0/0/0/0 |
| high_buf | base36 | `buf` | 6074/20 | truncated | 20 | 20 | 21/21/0/0/21/21 |
| lex_early_0005pct | base36 | `ACTLR_EL1_USAT_MASK` | 1/1 | complete | 1 | 1 | 9/457/401/47/1/1 |
| lex_early_01pct | base36 | `AIO_write` | 1/1 | complete | 1 | 1 | 5/161/141/15/1/1 |
| lex_early_1pct | base36 | `BSM_ERRNO_EPROCLIM` | 1/1 | complete | 1 | 1 | 24/399/337/38/1/1 |
| lex_boundary_inside_4096 | base36 | `BSM_F_SETLK_REMOTE` | 1/1 | complete | 1 | 1 | 23/1059/926/110/1/1 |
| lex_boundary_outside_4097 | base36 | `BSM_F_SETOWN` | 1/1 | complete | 1 | 1 | 35/496/414/47/1/1 |
| lex_mid_25pct | base36 | `coal_list` | 4/4 | partial | 4 | 4 | 339/4096/3399/358/4/4 |
| anchor_key_len | base36 | `key_len` | 71/20 | truncated | 20 | 20 | 119/2381/2074/188/21/21 |
| lex_mid_50pct | base36 | `key_larval_lifetime` | 1/1 | complete | 1 | 1 | 39/660/567/54/1/1 |
| lex_mid_55pct | base36 | `mach_syscall_name_table` | 4/4 | partial | 4 | 4 | 218/4096/3576/302/4/4 |
| lex_late_75pct | base36 | `recordCrash` | 1/1 | complete | 1 | 1 | 2/89/78/9/1/1 |
| lex_late_95pct | base36 | `uuidsz` | 3/3 | complete | 3 | 3 | 17/270/230/23/3/3 |
| lex_late_98pct | base36 | `vp_zerocopy` | 1/1 | complete | 1 | 1 | 49/633/521/63/1/1 |
| lex_late_9999pct | base36 | `~safe_allocation` | 2/2 | complete | 2 | 2 | 2/318/290/26/2/2 |
| mid_KOBJECT_RDESC | base36 | `KOBJECT_RDESC` | 1/1 | complete | 1 | 1 | 8/436/384/44/1/1 |
| mid_RNO_EP | base36 | `RNO_EP` | 12/12 | complete | 12 | 12 | 77/973/796/100/12/12 |
| mid_JECT_R | base36 | `JECT_R` | 11/11 | partial | 8 | 8 | 139/4096/3586/371/9/8 |
| mid_ordCra | base36 | `ordCra` | 1/1 | complete | 1 | 1 | 2/32/26/4/1/1 |
| mid_lock | base36 | `_lock` | 2078/20 | truncated | 20 | 20 | 60/1216/1074/82/21/21 |
| end_EPROCLIM | base36 | `EPROCLIM` | 2/2 | complete | 2 | 2 | 24/348/292/32/2/2 |
| medium_syscall | base36 | `syscall` | 233/20 | truncated | 20 | 20 | 36/1271/1136/99/21/21 |
| medium_dispatch | base36 | `dispatch` | 181/20 | truncated | 20 | 20 | 102/2545/2234/209/21/21 |
| medium_wql | base36 | `wql` | 72/20 | truncated | 20 | 20 | 21/21/0/0/21/21 |
| dense_early_SET | base36 | `SET` | 1314/20 | truncated | 20 | 20 | 21/21/0/0/21/21 |
| dense_early_MAX | base36 | `MAX` | 1844/20 | truncated | 20 | 20 | 21/21/0/0/21/21 |
| dense_early_underscore_S | base36 | `_S` | 9969/20 | unsupported | 0 | 0 | 0/0/0/0/0/0 |
| dense_early_underscore_T | base36 | `_T` | 5780/20 | unsupported | 0 | 0 | 0/0/0/0/0/0 |
| partial_k_PAGE | base36 | `PAGE` | 765/20 | truncated | 20 | 20 | 22/278/234/22/21/21 |
| holdout_short_ab | holdout16 | `ab` | 6774/20 | unsupported | 0 | 0 | 0/0/0/0/0/0 |
| holdout_short_e_acute | holdout16 | `é` | 0/0 | unsupported | 0 | 0 | 0/0/0/0/0/0 |
| holdout_short_underscore_x | holdout16 | `_x` | 839/20 | unsupported | 0 | 0 | 0/0/0/0/0/0 |
| holdout_boundary_zhong | holdout16 | `中` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |
| holdout_literal_plus_operator | holdout16 | `operator+` | 6/6 | complete | 6 | 6 | 6/434/392/36/6/6 |
| holdout_literal_star_void | holdout16 | `void*` | 1/1 | complete | 1 | 1 | 1/19/16/2/1/1 |
| holdout_literal_underscore | holdout16 | `a_b` | 145/20 | truncated | 20 | 20 | 21/21/0/0/21/21 |
| holdout_literal_percent_no_hit | holdout16 | `a%b` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |
| holdout_nfc | holdout16 | `café` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |
| holdout_nfd | holdout16 | `cafe\u0301` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |
| holdout_false_candidate_abcde | holdout16 | `abcde` | 0/0 | complete | 0 | 0 | 4/22/15/3/0/0 |
| holdout_sparse_proc_lock | holdout16 | `proc_lock` | 10/10 | partial | 3 | 3 | 223/4096/3600/273/3/3 |
| holdout_sparse_task_create | holdout16 | `task_create` | 6/6 | partial | 0 | 0 | 217/4096/3578/301/0/0 |
| holdout_high_error | holdout16 | `error` | 4089/20 | truncated | 20 | 20 | 58/1139/1002/79/21/21 |
| holdout_high_result | holdout16 | `result` | 1726/20 | truncated | 20 | 20 | 34/1032/922/76/21/21 |
| holdout_no_hit_absent_gram | holdout16 | `holdout_absent_qzxv_trigram` | 0/0 | complete | 0 | 0 | 0/0/0/0/0/0 |

## 测试与负控（本地 WSL Linux）

- `cargo test --locked -p xref-index --lib symbol_trigram_offline` → **9 passed**：
  - `unix_immutable_uri_preserves_literal_backslash_as_path_byte`：
    Unix 路径含空格/字面反斜杠时 URI 产生 `%20`/`%5C`，不把反斜杠变成目录
    分隔符；
  - `sidecar_roundtrip_matches_memory_state_order_work_and_deterministic_bytes`：
    合成同名多 ID、Unicode NFC/NFD、字面 `+%_*`、假候选 `abcde`、K+1
    truncated、600 稠密假候选导致 partial 空 entries、`<3` unsupported；写两次
    sidecar 字节相同，解码 postings/stats 与内存版相等，逐查询 page/work 相等；
    树内/关键名/既有输出被拒。
  - `sidecar_rejects_wrong_identity_version_truncation_checksum_counts_and_order`：
    错 snapshot/db path/fingerprint/count typed 拒绝；错误版本、magic、截断、
    校验和、统计计数、gram 顺序（重新计算校验和构造）全部 typed 拒绝；输入
    sidecar 字节不变，失败后原内存索引仍可查询、合法 sidecar 仍可解码。
  - #113 原有 6 项（10k/100k 稠密计数、预算边界、候选上限、Unicode/字面、输出
    边界等）继续通过。
- `cargo test --locked -p xref-index --test symbol_substring_trigram_sidecar` →
  **2 passed**（Linux；Windows 仅运行非 Unix 路径用例）：
  - `sidecar_roundtrip_cross_root_same_generation_mismatch_and_errors_preserve_inputs`：
    两个真实索引目录被强制使用**同名 generation** 但不同 root/符号表；A/B
    sidecar 互相错配均 typed `SidecarDatabasePathMismatch`；同根正向往返查询与
    独立 oracle/#113 内存一致；缺失/截断/错版本/错校验和拒绝；输出到
    `CURRENT`/索引内/既有 sidecar 拒绝；索引 `CURRENT`/sqlite 字节与整个索引树
    文件路径/大小前后一致；#108 行为保留。
  - `unix_literal_backslash_index_root_does_not_alias_nested_root_with_same_generation`：
    Unix 真实索引对照——索引根含字面反斜杠（如 `a\b`）与普通嵌套目录
    （如 `a/b`）同时建索引并强制同名 generation，符号不同；独立打开/查询和
    A sidecar 写出+重开都只返回 A 的符号、不返回 B 的符号，A sidecar 对 B
    同名根仍 typed `SidecarDatabasePathMismatch`，两个索引树条目前后不变。
- `cargo test --locked -p xref-index --test symbol_substring_trigram` → **1 passed**；
  `cargo test --locked -p xref-index --test symbol_name_substring` → **3 passed**。
- `python3 tools/test_bench_symbol_substring_trigram_sidecar.py -v` → **3 passed**：
  冻结查询集/顺序；build/open 探针顶层身份/模式/预算/repeats/query_count/
  sidecar 字段负控；roundtrip 比较检测 outcome/partial_reason/entries 顺序与
  身份/work 计数不一致；CI package job 新增该测试步骤。

## 文件大小与 fresh-process 成本测量

环境（保留在 manifest/results）：固定云主机 Linux `5.4.0-148-generic` x86_64，
AMD EPYC 7763 64-Core（Python 侧 256 CPU，Rust 侧 available_parallelism=64），
RAM 528,179,952 KB，起始 load average `[13.19, 13.85, 13.32]`（Rust 首次
probe）/ `[13.31, 13.89, 13.32]`（Python harness），未 drop OS page cache；
`runs=3` 个 fresh process/模式，`repeats=100` 次查询计时/条，运行顺序
`build-1 → open-1 → build-2 → open-2 → build-3 → open-3`；所有 open 运行读取
build-1 产生且未变化的同一 sidecar（正常页缓存条件，无 sleep/drop cache）；
延迟/内存为观测值，不设“必须更快”通过条件或 SLO。

**sidecar 文件大小：4,576,880 bytes（约 4.365 MiB，快照 SQLite 的 0.503%）**；
独立格式 v1；确定性 3/3 build 相同 SHA-256/blake3；无生产索引格式写入。

| 流程 | index open/build → ready p50（min..max）ms | +首个正确查询 p50（min..max）ms | fresh 进程墙钟 p50（min..max）s | 峰值 VmHWM p50（min..max）KB | 其他 p50 ms |
|---|---:|---:|---:|---:|---|
| fresh build（in-memory） | 703.37（693.43..704.77） | 703.38（693.44..704.78） | 0.9770（0.9765..0.9951） | 117,308（117,288..117,336） | sidecar 写出 146.51 |
| fresh open（sidecar + identity/checksum validation） | 741.32（741.09..745.96） | 741.32（741.09..745.96） | 0.8645（0.8626..0.8665） | 116,416（116,368..116,444） | sidecar decode 158.64 |

| 阶段（p50，ms；3 fresh 进程） | fresh build | fresh open |
|---|---:|---:|
| open manifest/immutable SQLite/validate（open_searcher） | 0.552 | 0.546 |
| load symbols（只读） | 239.535 | 239.059 |
| sort symbols | 158.842 | 157.638 |
| symbol table fingerprint | 186.950 | 182.071 |
| build postings / sidecar decode+validate | 112.601 | 158.641 |
| total build / total open（内部） | 703.371 | 739.049 |
| sidecar 写出（build 额外阶段） | 146.511 | - |

说明：

- 上述 `index_open_wall_ns`/`index_ready_plus_first_query_ns` 来自 probe：build
  模式为 `OfflineTrigramIndex::open_generation` 构建内存索引（不含随后单独统计
  的 sidecar 写出）到索引可用；open 模式为
  `open_sidecar_generation` 加载只读符号表 + 流式 sidecar 解码/身份/校验和/
  计数/顺序验证到索引可用；加上首条冻结查询执行时间得到首个结果时间，随后
  harness 用独立 oracle 确认该查询正确。`process_wall_s` 是 fresh 进程完整
  墙钟（build 模式额外包含 sidecar 写出 `sidecar_write.write_ns` 与 JSON
  报告，open 模式只读 sidecar）。
- **构建/打开阶段对比（p50，3 fresh 进程）**：
  - fresh build：`load_symbols` 239.535 ms + `sort_symbols` 158.842 ms +
    `symbol_table_fingerprint` 186.950 ms + `build_postings` **112.601 ms**，
    total build 703.371 ms；sidecar 写出另计 146.511 ms；
  - fresh open：`load_symbols` 239.059 ms + `sort_symbols` 157.638 ms +
    `symbol_table_fingerprint` 182.071 ms + `sidecar_decode/validate`
    **158.641 ms**，total open 739.049 ms。
- **RSS 与逻辑大小**：build 进程峰值 VmHWM p50 117,308 KB（约 114.56 MiB），
  open 进程峰值 VmHWM p50 116,416 KB（约 113.69 MiB）；结构逻辑估算仍为
  **81,834,820 bytes（约 78.04 MiB）**（符号 struct 51,074,304 B + 文本
  13,233,898 B + postings ordinals 14,750,392 B + Vec header 785,352 B +
  gram key 98,169 B + HashMap bucket 估算 1,892,352 B + 其他 329 B；不含
  allocator metadata/slack、SQLite 缓冲、二进制/栈）。两者始终分开报告；进程
  RSS 包含静态二进制、allocator、运行时和打开历史。
- **查询分布**（52 条，每查询 1 次首次 + 100 次重复）：build/open 首次 p50
  分别 0.00518 ms / 0.00570 ms，p95 0.019376 / 0.017623 ms；repeat 均值 p50
  0.001603 / 0.001420 ms；均与 #113 查询语义/work 完全相同，仅作观察。
- **实际有没有优势（关键解读）**：在本次固定 XNU 399,018 symbols、正常页缓存、
  同一机器上，`open sidecar + 身份/完整性验证` 到首个正确查询的 p50 为
  **741.32 ms**，而 fresh process 直接重建内存索引只有 **703.37 ms**：重开
  **没有更快，反而慢约 37.95 ms（约 5.4%）**。原因是两侧都要加载/排序/指纹
  399k 符号表（约 579 ms），sidecar 的流式解码/校验和/身份验证 p50
  158.64 ms 比重建 postings 的 112.60 ms 更慢，且多出 4.58 MB 磁盘文件。
  `process_wall_s` 上 open（0.8645 s）低于 build（0.9770 s）只是因为 build
  进程还额外写出了 sidecar（146.51 ms）和更大的报告；若只是每次回答查询，
  sidecar 写出并非必需。因此**本次实测没有观察到“重开比每次重建值得”的收益**，
  不支持据此进入持久 sidecar 切片；如果未来要重新评估，需要显著降低符号表
  加载/排序/指纹固定成本或优化 sidecar 解码并有冷缓存/真实生命周期数据。
  该结论仅适用于本样本/本机/正常缓存，不是对其它规模或冷启动的断言。

## 一键复跑

```bash
# Rust 测试（模块 + sidecar 真实 A/B 同名 generation + #113/#108 回归）
cargo test --locked -p xref-index --lib symbol_trigram_offline
cargo test --locked -p xref-index --test symbol_substring_trigram_sidecar
cargo test --locked -p xref-index --test symbol_substring_trigram
cargo test --locked -p xref-index --test symbol_name_substring

# harness 负控
python3 tools/test_bench_symbol_substring_trigram_sidecar.py -v

# 构建静态 musl 离线 sidecar 探针（本票实际二进制来自干净 b24bf87）
cargo build --locked --release --target x86_64-unknown-linux-musl \
  -p xref-index --example symbol_substring_trigram_sidecar_probe

# 固定 XNU 快照 fresh-process build/open 测量（--out 必须是树外新目录）
python3 ~/openxref-bench/bench-symbol-substring-trigram-sidecar.py \
  --corpus ~/decompile/xnu \
  --index ~/openxref-bench/symbol-substring-recall-111-final2/index \
  --snapshot gen-1797987372992 \
  --sidecar-probe ~/openxref-bench/symbol_substring_trigram_sidecar_probe-114-final \
  --memory-results ~/openxref-bench/symbol-substring-trigram-rust-xnu-f6217f8.results.json \
  --baseline-queries ~/openxref-bench/symbol-substring-recall-queries.json \
  --holdout-queries ~/openxref-bench/symbol-substring-trigram-holdout-queries.json \
  --repeats 100 --runs 3 \
  --out ~/openxref-bench/symbol-substring-trigram-sidecar-114-final2
# exit 0; status=success; 52/52 roundtrip memory/build/open parity; index tree unchanged
```

归档依据：探针输出报告在 `out/runs/run-{1..3}/build-report.json` 和
`open-report.json`（sha 记录于 results 的 run summaries）；sidecar 输入只读
未变、索引树未变、快照指纹未变均在 manifest/results 中记录。

## 结论与边界（仅据本测量）

1. **离线往返原型成立**：独立版本化 sidecar（OXTRSIDE v1）可在固定 XNU
   generation 上确定性写入、流式有界解码并通过完整身份（canonical DB path +
   generation + symbol count + blake3 符号表指纹）和完整性校验；52 条冻结查询
   与 #113 内存版、`build`/`open` 三路径逐项一致；错配/损坏/截断/版本/顺序/
   计数全部 typed 拒绝，错误后输入仍可查询且字节不变；输出只写树外新文件，
   索引树和 sidecar 输入均只读未变。
2. **成本结论（不预设收益）**：sidecar 文件 4,576,880 bytes（0.503% 快照
   SQLite）；但本次在正常页缓存下，fresh-process 重开 p50 741.32 ms 比每次
   重建 703.37 ms 慢约 38 ms（5.4%），峰值 RSS 相近（116.4 vs 117.3 MiB）；
   固定符号表加载/排序/指纹成本占大头，sidecar 解码 158.6 ms > 重建 postings
   112.6 ms。**本样本没有显示持久 sidecar 重开的优势**；不因此扩到生产或
   进入持久 sidecar 切片。
3. **后续边界**：生产持久化生命周期（增量更新、GC/发布、并发、冷缓存、
   内存/磁盘配额、跨主机可移植路径策略和短查询策略）全部另拆，不在本票；
   本票不宣称 AOSP 检全或 SLO。

## 限制

- 单一固定公开 XNU L1 heuristic 快照，52 条固定查询，不是随机总体/跨仓库
  估计；不外推 AOSP。
- fresh process 测量 3 次/模式、100 次查询重复；单机、正常页缓存、未 drop
  cache、无 SLO 阈值；Rust 静态 musl 二进制由本地 WSL 工具链构建后在计算云
  运行。
- sidecar 格式是原型专用 OXTRSIDE v1，不是生产索引格式；没有写任何正式索引
  文件；输出边界要求树外新文件，不覆盖任何既有文件。
- 未实现增量更新、持久化生命周期/GC/发布、服务/API/Web 接入或短查询迁移；
  不把 baseline+prototype 拼接当已实现。
