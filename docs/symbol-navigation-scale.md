# 固定快照符号导航规模与召回基准（#257）

本文件记录 `tools/bench-symbol-navigation-scale.py` 的方法、路由契约、
公开脱敏归档和 10k/100k/Linux/Git A/B smoke 的真实实测结果。它只新增
benchmark/validator/tests/docs，不修改生产 Rust/SQL/index/schema/部署，
不修改 #256 文件/目录导航工具及其归档、#111 符号 recall 工具及其归档，也不
改已有 `docs/data/` 文件的字节。

归档由同一 clean release binary（commit `5ff64bba277dca20ed3847d1d3c3d84f027dcacc`，
`dirty=false`，version `0.1.0`，`index_format=22`）和同一 harness 版本生成；
所有归档均通过离线 verifier。没有 latency SLO、pass threshold 或强制正收益
结论。

## 1. 身份、环境与归档

| 项 | 值 |
| --- | --- |
| clean Linux musl release binary | `xref`，23,993,360 bytes，SHA-256 `d285ebcb5dfcbd7f23e7a6ab54d647b61942f6222f688b4f706d315bf97a2a0d` |
| repo commit / dirty | `5ff64bba277dca20ed3847d1d3c3d84f027dcacc` / `false` |
| harness | `tools/bench-symbol-navigation-scale.py`，SHA-256 `98ead96ee6c6f48f6d24aa3659af684eb0b135624ca60d4145377eecb8233c66` |
| harness build fingerprint | `c619c51021abe438e3e03b67dd110a2cde467f1ac7ca531032b6ad21f6bc9454` |
| 归档主机环境 | Linux x86_64 共享基准主机（kernel/CPU/RAM/磁盘详情已脱敏；各归档 `environment` 字段已脱敏） |
| 测量方式 | 单机 loopback HTTP、固定 pin；每 query 1 次显式 warmup + 20 次 warm measured + 每 generation 一次顺序 reopened pass；warmup/warm/reopened 分开统计，绝不混用，reopened 不称为每 query OS cold |

公开归档（`docs/data/`）：

| 归档 | bytes | SHA-256 |
| --- | ---: | --- |
| `symbol-navigation-scale-10k-5ff64bb.results.json` | 1,993,170 | `a196d57a9481f8c84b3813e92b77bf38f5274899ad1f1eba457ab0496bdf29f4` |
| `symbol-navigation-scale-100k-5ff64bb.results.json` | 4,833,823 | `9a1ff161267a17a71fd235f0ae29ba7a7979d2c6394aebc631436d468646bc09` |
| `symbol-navigation-scale-linux-v6.12-sched-5ff64bb.results.json` | 1,785,622 | `1b2b626b84060ce43827946246a2a927b0103242867ee8e5fd83610f25195620` |
| `symbol-navigation-scale-git-smoke-5ff64bb.results.json` | 774,281 | `054573507b458ec7441cf716c378eba7fc1aa83e6f18289e1224512f239b1f7c` |
| `symbol-navigation-scale-1m-5ff64bb.preflight.json` | 1,487 | `021c3c286cd0e0e8dde2243beff911fe210c19e521b8b7449959199ed42d1868` |

`10k`/`100k` 是 **实际 indexed symbols** 目标，不是文件数：归档同时记录
`corpus.files`、`corpus.symbols`、`raw_sqlite.symbols` 和每个 generation 的
SQLite/manifest 符号计数；实际规模是 10,000 和 100,000 symbols（对应 357 和
22,857 个文件）。1M 只做资源 preflight，未生成/索引/测量任何 1M 语料。

## 2. 语料与冻结查询矩阵

### 2.1 确定性 synthetic indexed-symbol 阶梯

`--fixture synthetic --symbols N` 生成确定性语料（默认 10,000，seed
`20261230`，generator version 2）：

- 10 个固定 special 文件贡献 8,614 个 indexed symbols，覆盖：4096 预算边界
  的高密 bucket（4,200 个同名 `hot_density_name`，按类容器区分）、>4096 的
  beyond-budget/outside 行、20 个同名 `A_budget_exact`、唯一 rare、长名、
  大小写、NFC/NFD、中文/Unicode、空格/`%`/`+` 字面操作符、同名重载/不同
  容器、声明/定义和跨文件。
- 其余 symbols 由每个贡献 4 个 symbols 的确定性 bulk C 文件
  （`AaaHotCommon` + 唯一 `rare_NNNNNN`）以及 1..3 个 symbols 的 fill 文件
  补齐，恰好达到目标：10k = 10 special + 346 bulk + 1 fill（fill 2 symbols）
  = **357 文件 / 10,000 indexed symbols**；100k = 10 + 22,846 + 1（fill 2）
  = **22,857 文件 / 100,000 indexed symbols**。行索引时强制校验实际
  SQLite/manifest symbols 等于目标；verifier 也重算 layout/files/source digest
  并检查目标与原始事实一致。

### 2.2 公开 Linux Git 切片

`--fixture linux` 使用公开的 `torvalds/linux` `v6.12`
commit `adc218676eef25575469234709c2d87185ca223a` 的 7 个
`kernel/sched` 文件（`core.c`、`fair.c`、`pelt.c`、`pelt.h`、`sched.h`、
`sched-pelt.h`、`cpufreq_schedutil.c`，共 801,013 bytes）。harness 在临时目录
用真实 Git 仓库/commit 创建 fixture，逐文件校验公开 SHA-256 与 Git blob SHA-1，
把真实文件内容物化后索引；报告保存每个文件的公开 URL 模板、bytes、SHA-256、
git blob SHA-1 和文本，verifier 重新计算 digest/source facts。该切片有 7 个
文件、5,122 indexed symbols。

### 2.3 真实 Git A/B smoke

`--fixture smoke` 建立两个真实 Git commit 的 A/B generation：B 增加前缀行让
同一 symbol 的捕获行位置移动、将 `renamed_alpha` 从 `rename_old.py` 移到
`rename_new.py`、新增 `added_beta`，并保留同名/重载/Unicode/容器/声明与定义
位置。A 的 symbol id 1 是 `decl_method`，B 的 id 1 是 `added_beta`：固定 pin
的 location 查询按 B 的真实 id 归属回答，不静默回退到 A/CURRENT；旧 pin 或
跨 generation pin 返回 409。

### 2.4 冻结 query 清单

每个 fixture/generation 的完整 query 清单在 `query_manifest.queries` 中冻结，
`digest_sha256` 绑定 binary、repo commit、index_format、harness、pin、实际
files/symbols/source_digest、warmup/warm/reopened 次数。verifier 不信任报告里
改过的清单，而是按 fixture 规则重建完整矩阵并要求逐项相等；删除整组 route、
替换查询并重算 digest 都会被拒绝。

| fixture | queries | controls | 覆盖要点 |
| --- | ---: | ---: | --- |
| synthetic 10k/100k | 71 | 8 | 5 路由全覆盖；legacy role/limit clamp/offset、prefix K=20/100、substring K=1/20/100/长名/空格/Unicode/NFC/NFD、qualified 重载/容器/边界/outside/missing metadata、location 多候选定义/声明/Unicode/未知；高密 bucket 与 >4096 预算 |
| Linux 7-file | 32 | 8 | 真实 kernel/sched 符号：高频 `rq`/`sched`/`task`、rare、no-hit、声明、大小写、Unicode no-hit、qualified 容器、定义/未知 location |
| smoke A/B | 44 | 10 | A/B 双 generation；同名不同捕获、rename、跨文件/同文件、A/B id 归属、错 pin/跨 generation pin、disabled opt-in 409、未知 location |

`controls` 固化 route+params+pin+anchor 一对一预期：五条路由的错 pin 409、
`location_unknown` 404、默认未开启 substring/qualified 的 409、smoke 的跨
generation pin/ID 控制。报告每 query 保留逐 request 的 `request_id`、phase、
seq、status、body_bytes、有限 latency_ms、response digest、outcome、error_code、
result_count、partial/empty/complete/truncated 和 work；summary 分 warmup/warm/
reopened 给出 n/errors/partial/empty/p50/p95/max；recall/规模/资源/身份均独立
校验。所有接受的 HTTP JSON 终态（含错误响应）必须 `body_bytes>0` 且
`0 <= latency_ms <= http_timeout_s*1000`；control 同样要求 body>0 和有限
latency。

## 3. 路由契约、oracle 与精确/部分语义

Oracle 不取自 HTTP：raw oracle 来自只读 SQLite 的 `files/symbols/symbol_locations`
原始行和重建的源码文本（generated special/bulk 或 Git blob 内容），每个 query
保存 `raw_oracle` 并绑定 `raw_oracle_digest`。**review 修复后**每个 generation 在
归档中额外保存冻结全量符号事实 `oracle_facts`（`gzip-base64-canonical-json-v1`：
完整 files/symbols/symbol_locations 有序表，含 payload SHA-256、counts 与
raw_symbols/locations digest），manifest bindings 与 `raw_oracle_digest` 绑定
`oracle_facts_digest`。Verifier 解码校验其 counts/digests 与 `raw_sqlite` 逐项
一致，并与 reconstructed source 文件集合/size/metadata、location 字节范围、
`raw_targets` 身份交叉约束；随后用同一份全量 RawIndex facts 现场重算每条 query
的 legacy/prefix/substring/qualified/location `raw_oracle`（含 total_symbols、
预算内外 ordinals/top_k）并要求与归档 `raw_oracle` 逐字段相等，再重算预期
payload、排序/代表位置/UTF-16 行字符、outcome、work、candidate 数、recall 与
summary，对拍捕获响应和逐事件记录。因此删除预算外匹配/改写 total_matches/
qualified exact 等（即使重算 raw_oracle_digest/recall_summary）会被
`raw_oracle_mismatch` 拒绝；原始 HTTP 事件与派生值保持真实归档未变。

| 路由 | 请求/开关与响应 | 排序、预算与 partial 语义 | oracle 与 work |
| --- | --- | --- | --- |
| `GET /api/v1/symbols`（legacy） | 严格 `snapshot_id` + `name`，可选 `role`/`limit`/`offset`；limit 默认 50、clamp 1..500，offset 0..10000；响应 `snapshot_id,symbols[],next_offset,complete` | SQL `name LIKE %escaped%`（ASCII 大小写不敏感，`%`/`_`/`\` 字面转义）；顺序 `(name==输入 desc, length(name), name bytes, id)`；代表位置 definition 优先再最低 location_id；`complete=false` 是 partial，不当作完整 | 响应无公开 work：`work_availability.available=false`，给 `source=unavailable` 与独立 raw oracle `total_rows`；oracle 校验排序、候选/代表位置、源字节 UTF-8 边界与 0-based UTF-16 `start/end_line/character` |
| `GET /api/v1/symbols/name-prefix` | 严格 `snapshot_id/prefix/limit`（默认 20，1..100）；响应 `snapshot_id,prefix,limit,entries[],truncated` | 完整符号名 UTF-8 字节前缀，顺序 `(name bytes asc, id asc)`；K+1 lookahead 决定 `truncated`；truncated 是 partial | 响应无公开 work：unavailable + 独立 raw `match_count`/`ordered_matches`；oracle 校验前缀、唯一性和严格升序 |
| `GET /api/v1/symbols/name-substring` | 必须 loopback 且 server 显式 `--symbol-name-substring` opt-in；默认 409 `symbol_name_substring_unavailable`；严格 `snapshot_id/substring/limit`；响应 `snapshot_id,substring,limit,entries[],outcome` | 单一有序 cursor 按 `(name bytes,id)`，硬扫描预算固定 **4096** 行，不随 K 或无关符号数扩大；K+1 命中可提前 `truncated`；预算检查先于 EOF，因此总行数 >=4096 时可能 `budget_exhausted`（entries=min(K, 预算内匹配数)）；`complete/truncated/budget_exhausted` 绝不压平成 complete/no-match，cutoff 不改 | 响应无公开 work：unavailable + 独立 raw `total_matches/matches_within_scan_budget/first_match_ordinal/k_plus_1_match_ordinal/top_matches`，并给独立 `oracle_work` 行/匹配计数（不含 SQLite VM steps）；`#111` `expected_query_result` 同口径推导 |
| `GET /api/v1/symbols/name-qualified` | 必须 loopback 且 `--symbol-name-qualified` opt-in；默认 409 `symbol_name_qualified_unavailable`；严格 `snapshot_id/container/name/limit`（1..100）；响应 7 字段含 `outcome,work` | 同名精确桶按 `id` 升序单一 cursor，`LIMIT 4096`；container 精确相等（大小写/归一化不折叠），NULL/空 container 计 unqualified 且绝不匹配；outcome 为 `complete/truncated/budget_exhausted/missing_qualification_metadata`（后者要求 cursor 耗尽、entries 空、matches_seen=0、unqualified>0）；预算命中但未达 EOF 仍是 `budget_exhausted` | 公开 `work`: `algorithm=sqlite_symbols_name_index_qualified_cursor`, `scan_budget=4096`, `scanned_rows`, `matches_seen`, `unqualified_container_rows`, `entries_returned`, `cursor_probes=1`, `sqlite_vm_steps`（0..i32 max，不可离线复算；逐 request 与 capture 绑定，其余计数器独立复算）；`work_availability.available=true` |
| `GET /api/v1/symbols/location` | 严格 `snapshot_id` + 正十进制 `symbol_id`；固定 pin；located/200 带 9 字段 `location`（0-based UTF-8 字节半开区间，1-based line/byte col 原样缓存），no_readable_location/200 无 location，unknown/404；>4096 候选且无有效定位则 500 `symbol_location_limit_exceeded` | location 代表选择按最低 location_id 扫描，definition 立即选中，否则 declaration 优先再最低 id；验证路径/role/字节边界/line-col；未知/无位置/超限不混淆 | 响应无公开 work：unavailable + 独立 raw oracle 候选数/identity；oracle 校验候选按 id 排序、源码字节范围/UTF-8 边界与原始 line/col/end_line/end_col |

**Recall 口径**（明确分母，不改 cutoff、不把 partial 当 complete）：

- `oracle_top_k_count` = oracle 预期 Top-K/页 identity 列表长度；`top_k_recall`
  = 实际返回 identity 与 oracle Top-K 的交集数（按集合去重）/分母，分母 0 时为
  `null`。legacy 用预期页 symbols，prefix 用 raw ordered matches[:limit]，
  substring 用 `top_matches`（min(limit,total_matches)），qualified 用
  `oracle_top_k_matches`，location 对 located/no_readable 计 1、unknown 计 0。
- `in_budget_expected_count` = 独立推导的预期页 entries 数；
  `in_budget_recall` = 实际 entries 与预期 entries 的交集 / 分母，分母 0 时为
  `null`。顺序/重复/完整 payload 另外逐字段精确对拍，不靠集合掩盖顺序错误。
- `candidate_count` 是各路由的**全量 oracle 候选/匹配数**（legacy `total_rows`、
  prefix `match_count`、substring `total_matches`、qualified
  `exact_matches_total`、location `candidate_total`）。`partial_empty_with_oracle_matches`
  当且仅当 `budget_exhausted`、entries 为空且 `candidate_count>0`；`recall_summary`
  汇总 overall/routes/categories 的 query 数、分子/分母/率、
  `budget_exhausted_count`、`missing_qualification_metadata_count` 与
  `partial_empty_with_oracle_matches_count`。

**复杂度路径说明**（基于当前实现结构，不是新增性能/SLO 承诺）：

- legacy `/symbols` 的 `%name%` LIKE 无法只用前缀索引，匹配阶段随符号表规模
  增长（线性扫描路径），再按键排序并受 limit/offset clamp 限制；10k→100k 的
  p50/p95 增长与此一致。
- prefix 走名称 B-tree 范围（对数下界 + 返回行数）；location 走标识/位置索引
  与有限候选扫描（对数查找 + 候选数）；两者与全表规模基本非线性增长。
- substring 是**按固定 4096 行预算封顶**的有序 cursor 路径：单次最多读取
  4096 个符号行，预算内命中/提前 K+1 决定 truncated/budget_exhausted；它不是
  全表召回，也不改变 cutoff。
- qualified 只扫描同名精确桶（最多 4096 个同 name 行），不扫描无关名称；桶内
  为线性、受固定预算封顶。

## 4. 真实实测结果

以下均为上述 clean binary/harness 的实际归档结果。逐 query、逐 request 事件
和 p50/p95/max 明细在归档 JSON 中；latency 单位为 ms，p50/p95 使用 nearest-rank。
表格中的 route latency 是该 fixture 该 route 所有 query 的 20 次 warm measured
样本池化后的统计（仅作观察，不是 SLO；不混入 warmup/reopened）。

### 4.1 规模、构建、索引与 RSS

| fixture | 文件 | indexed symbols | index dir bytes | build wall (s) | build peak RSS (KB) | warm server RSS peak (KB) | reopened RSS peak (KB) | queries / requests |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| synthetic 10k | 357 | 10,000 | 7,538,824 | 0.625 | 32,196 | 14,856 | 14,808 | 71 / 1,562 |
| synthetic 100k | 22,857 | 100,000 | 97,651,343 | 13.826 | 180,284 | 32,280 | 32,264 | 71 / 1,562 |
| Linux v6.12 sched | 7 | 5,122 | 17,318,566 | 1.092 | 46,068 | 14,640 | 14,600 | 32 / 704 |
| smoke A / B | 6 / 7 | 27 / 28 | A 352,021 / B 353,292 | A 0.123 / B 0.121 | A 18,244 / B 18,368 | A 11,968 / B 11,968 | A 11,320 / B 11,308 | 44 / 968 |

10k 与 100k 各有 8 个 controls；Linux 8 个；smoke 10 个。每 query 记录 1 次
warmup、20 次 warm measured 和 1 次该 generation 顺序 reopened pass；warm RSS
采样为 Linux `/proc/<pid>/status` 每 20ms 的峰值，build peak RSS 来自
`/usr/bin/time -v`。构建/索引均被 verifier 检查 exit=0、facts misses=文件数、
manifest/files/symbols 对齐和只读请求前后 index 指纹不变。

### 4.2 各路由 warm measured latency（ms）

synthetic 10k：

| route | queries | warm samples | p50 | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: |
| `/api/v1/symbols` | 14 | 280 | 1.444 | 2.740 | 3.361 |
| `/api/v1/symbols/name-prefix` | 14 | 280 | 0.321 | 0.907 | 1.235 |
| `/api/v1/symbols/name-substring` | 19 | 380 | 2.468 | 2.846 | 11.600 |
| `/api/v1/symbols/name-qualified` | 18 | 360 | 0.295 | 2.803 | 3.401 |
| `/api/v1/symbols/location` | 6 | 120 | 0.276 | 0.364 | 0.722 |

synthetic 100k：

| route | queries | warm samples | p50 | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: |
| `/api/v1/symbols` | 14 | 280 | 8.009 | 25.405 | 26.588 |
| `/api/v1/symbols/name-prefix` | 14 | 280 | 0.235 | 0.898 | 1.937 |
| `/api/v1/symbols/name-substring` | 19 | 380 | 2.615 | 3.089 | 4.278 |
| `/api/v1/symbols/name-qualified` | 18 | 360 | 0.317 | 2.870 | 3.111 |
| `/api/v1/symbols/location` | 6 | 120 | 0.277 | 0.376 | 0.457 |

Linux 7-file：

| route | queries | warm samples | p50 | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: |
| `/api/v1/symbols` | 7 | 140 | 1.222 | 3.486 | 4.657 |
| `/api/v1/symbols/name-prefix` | 6 | 120 | 0.273 | 0.827 | 1.101 |
| `/api/v1/symbols/name-substring` | 10 | 200 | 2.794 | 3.165 | 3.497 |
| `/api/v1/symbols/name-qualified` | 5 | 100 | 0.266 | 0.493 | 0.692 |
| `/api/v1/symbols/location` | 4 | 80 | 0.367 | 0.666 | 0.810 |

smoke A/B（44 queries 合并两 generation 的 warm 样本）：

| route | queries | warm samples | p50 | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: |
| `/api/v1/symbols` | 9 | 180 | 0.471 | 0.649 | 1.049 |
| `/api/v1/symbols/name-prefix` | 8 | 160 | 0.238 | 0.371 | 0.540 |
| `/api/v1/symbols/name-substring` | 9 | 180 | 0.242 | 0.362 | 0.484 |
| `/api/v1/symbols/name-qualified` | 9 | 180 | 0.256 | 0.456 | 1.882 |
| `/api/v1/symbols/location` | 9 | 180 | 0.279 | 0.409 | 0.567 |

### 4.3 Recall / outcome 观察

| fixture | queries | positive top-K queries | top-K numerator/denominator（率） | in-budget numerator/denominator（率） | budget_exhausted queries | missing_qualification_metadata | partial-empty with oracle matches |
| --- | ---: | ---: | --- | --- | ---: | ---: | ---: |
| synthetic 10k | 71 | 64 | 694 / 721 = 0.962552 | 694 / 694 = 1.0 | 19 | 1 | 7 |
| synthetic 100k | 71 | 64 | 694 / 721 = 0.962552 | 694 / 694 = 1.0 | 19 | 1 | 7 |
| Linux | 32 | 23 | 305 / 333 = 0.915916 | 305 / 305 = 1.0 | 7 | 1 | 2 |
| smoke A/B | 44 | 37 | 41 / 41 = 1.0 | 41 / 41 = 1.0 | 0 | 1 | 0 |

top-K 分母包含全部 oracle Top-K 身份；对于 substring `budget_exhausted` 或
qualified `budget_exhausted/outside` 的查询，部分 oracle Top-K 位于固定 4096
预算之外而不可返回，因此 top-K recall 小于 1 是明确记录的部分召回，不是把
partial 当完整。in-budget recall 的分母只含独立推导的预期页 entries，本次
全部命中（分母 0 时为 null）。`partial_empty_with_oracle_matches_count` 明确
保留“有 oracle 候选但预算内 0 条”的 partial-empty 查询；`missing_qualification_metadata`
单独计数，绝不压成 complete no-match。

### 4.4 Smoke 关键断言（归档逐项验证）

- A/B pin 不同；`a-symbols-rename` 捕获 `rename_old.py`，`b-symbols-rename`
  捕获 `rename_new.py`；同名 `shared_position` 行从 A 的 7 到 B 的 10。
- `a-loc-shared` 对 `decl_method` 有 hpp declaration + cpp definition 两个候选，
  按契约选中 `lib/cpp_shared.cpp` definition；`b-loc-cross-gen-a-id` 用 A 的
  symbol id 1 在 B 固定 pin 上得到 B 的 `added_beta`（不是 A 的 `decl_method`），
  证明固定 pin 的 ID 归属、无静默跨 generation fallback。
- 五路由错 pin、`location_unknown`、默认服务器 substring/qualified disabled
  409、smoke 跨 generation pin/跨 generation location pin 控制全部命中预期，
  每个 control 记录 status/code/payload digest/body>0/latency。

## 5. 1M preflight（仅 preflight，未执行）

`symbol-navigation-scale-1m-5ff64bb.preflight.json` 记录
`symbols_requested=1,000,000`、`files_estimated=247,857`（按 10k/100k 同款
layout 计算）、保守规划估算（disk 3,079,315,456 bytes、RAM 5,490,000 KiB）、
环境检查结果、`status="preflight_only"`、`executed=false`、`allow_1m=false` 与
blockers（preflight only；需要显式 `--allow-1m` opt-in）。本轮没有生成 1M
语料、没有建 1M 索引、没有 1M 查询或延迟数据，也没有虚构 `report.json`；
`run --fixture synthetic --symbols 1000000` 在无 `--allow-1m` 时只写
`preflight.json` 并以非零退出，verifier/tests 拒绝伪造 1M 结果。

## 6. 安全输出、冻结校验与离线 verifier

- **输出 guard**：复用 #256 外部路径/祖先/文件系统根/home/repository 保护；
  输出目录必须有独立 marker `.openxref-symbol-navigation-scale-output.json`
  （kind `openxref-symbol-navigation-scale-output`，schema_version 1，绑定当前
  harness SHA-256）才允许复用/`--force` 清理，拒绝无 marker 旧目录、symlink
  路径、symlink/hardlink marker、坏 JSON/字段/身份不匹配；报告和 preflight
  用原子写（同目录独占临时文件 + fsync + replace，拒绝 symlink/hardlink 目标）。
- **脱敏/allowlist**：公开报告只能出现白名单字段；递归扫描所有字符串值，拒绝
  private cloud 地址、posix 私有路径、Windows drive 路径、自定义 forbidden
  marker 和 harness/环境私有路径；归档通过脱敏自检。
- **完整 oracle facts 绑定（review 修复）**：`oracle_facts` 每 generation 仅存
  一份全量压缩事实表，不从 per-query 局部自报值推导；manifest bindings 包含
  `oracle_facts_digest`，`raw_oracle_digest` 也绑定该 digest；负控覆盖
  7 条 partial-empty-with-matches 预算外匹配整组清零并重算
  `raw_oracle_digest`/`recall_summary`、`total_symbols` 偏离 generation 计数、
  `oracle_facts` payload/counts 篡改，全部 `raw_oracle_mismatch`/相关 typed 拒绝。
  **流式解压资源上限（review 修复）**：压缩输入上限 32 MiB，解码使用分块
  `gzip.GzipFile.read(min(1MiB, remaining+1))` 流式累积并在超过 128 MiB cap 的
  第一时间拒绝（不先整块 `gzip.decompress` materialize）；测试用真实 smoke
  payload 3048/3047 B 与 3258/3257 B 边界及压缩 bomb 验证 cap 严格生效。
- **独立 verifier**：`verify --report ...` 独立重算 source digest、生成 layout、
  raw oracle 排序/代表位置/UTF-16/line-col、预期 payload/outcome/partial/
  complete/empty/truncated、candidate 数、qualified work（除 VM steps 外全部
  复算）、recall 与 aggregate summary、每 phase 事件计数/顺序/唯一 request id/
  response digest/body>0/有限 deadline latency、build/index/server 规模资源、
  identity/build fingerprint、冻结 manifest 与 query 矩阵、controls 一对一
  canonical 绑定。测试覆盖 coordinated tamper 拒绝：删除整个 route 组/替换查询
  并重算 manifest digest、coordinated raw oracle/work/partial/outcome/body=0/
  latency 超 deadline/负值/NaN、control clone/错 pin/错 anchor/坏 digest、
  规模/身份/index/环境/allowlist/私有路径泄漏、1M 伪造、旧文件 bytes 不变。
- **旧文件保护**：测试逐项对比 `git HEAD` blob 与工作树（允许 Windows CRLF），
  确认 #256/#111 工具、测试及 `docs/data/` 所有旧归档 bytes 未被修改；本次只
  新增 `docs/data/symbol-navigation-scale-*` 文件。

## 7. 限制与未完成项

- 单机 loopback HTTP 观察，不是生产容量/SLO/吞吐结论；没有强制正收益断言。
- synthetic 是确定性人工语料（不是 AOSP/真实代码库），10k/100k 只证明该固定
  阶梯下的行为；Linux 是公开 7 文件 `kernel/sched` 切片，不是完整可构建内核树。
- L1 heuristic 符号索引只代表 parser 派生 identity，不是语义真值；recall 是
  固定冻结查询矩阵的观察，不是随机样本或查询总体估计。
- substring/qualified 的 4096 行扫描预算和既有 API 语义保持不变；返回 partial
  时仍有 oracle Top-K 预算外候选，不能用 partial 响应声称完整召回。
- 1M 只完成资源 preflight；未执行 1M，不声称 1M 性能/规模结果。
- 本工具不修改生产 Rust/SQL/index/schema/部署，也不触碰 #256/#111 工具和旧
  归档 bytes。

## 8. 复现（命令示例）

输出必须位于仓库外（guard 拒绝仓库/祖先/root/home/symlink）；下面使用通用
占位路径，不包含任何私有目录：

```bash
python3 tools/bench-symbol-navigation-scale.py run \
  --fixture synthetic --symbols 10000 \
  --out "$HOME/openxref-symbol-scale-10k" \
  --binary target/release/xref \
  --samples 20 --warmup 1 --reopened 1 --force
python3 tools/bench-symbol-navigation-scale.py run \
  --fixture synthetic --symbols 100000 \
  --out "$HOME/openxref-symbol-scale-100k" \
  --binary target/release/xref \
  --samples 20 --warmup 1 --reopened 1 --force
python3 tools/bench-symbol-navigation-scale.py run \
  --fixture linux --linux-slice-dir "$HOME/linux-v6.12-sched-slice" \
  --out "$HOME/openxref-symbol-scale-linux" \
  --binary target/release/xref \
  --samples 20 --warmup 1 --reopened 1 --force
python3 tools/bench-symbol-navigation-scale.py run \
  --fixture smoke --out "$HOME/openxref-symbol-scale-smoke" \
  --binary target/release/xref \
  --samples 20 --warmup 1 --reopened 1 --force
python3 tools/bench-symbol-navigation-scale.py preflight --symbols 1000000
python3 tools/bench-symbol-navigation-scale.py verify \
  --report docs/data/symbol-navigation-scale-10k-5ff64bb.results.json
python3 tools/test_bench_symbol_navigation_scale.py -v
```

`run --fixture synthetic --symbols 1000000` 在没有 `--allow-1m` 时只输出/写入
preflight 并以 2 退出；不要在本交付中把 preflight 当 1M 实测。
