# 固定快照文件路径字面子串候选加速离线实证（#259）

本文件记录 `tools/bench-file-path-substring-candidates.py` 的离线实证方法、
独立 verifier、公开脱敏归档和结论。**本票只调查** legacy
`GET /api/v1/files?path=...` 任意字面子串查询的候选加速是否有实际价值；
不改生产 Rust/SQL/index/schema/route/cache/部署，不修改 #205/#203/#256/#257/#258
已有工具/测试/旧归档 bytes，不写捕获数据库，不引入持久 sidecar，不预设必须
上线或必须正收益。所有归档只通过离线工具输出；review 修复仅重绑 harness
identity/manifest digest，未改任何实测样本或计数。

## 1. 范围、基线与身份

- 仓库基线：`b82349e22e35d267319d4bbfbbd82746716df1e4`（`main`）。从
  `5ff64bb` 到 `b82349e` 没有 Rust 生产代码改动（仅 web/docs/tools/CI），
  因此实测使用现有 clean release binary，实际 `build-info` 为：
  - commit `5ff64bba277dca20ed3847d1d3c3d84f027dcacc`，`dirty=false`
  - version `0.1.0`，`index_format=22`
  - Linux musl `xref`：23,993,360 bytes，SHA-256
    `d285ebcb5dfcbd7f23e7a6ab54d647b61942f6222f688b4f706d315bf97a2a0d`
- harness：`tools/bench-file-path-substring-candidates.py`，178,971 bytes，
  SHA-256
  `17c69e596d19998e95cf3438f41ae1b2a25b53614512379a84b260bd28d49f3e`
- build fingerprint：
  `2c1543f6a4e3c6924e67cfefc0e9795a51064788caccab3ed95f3ae17876d437`
- 归档环境：Linux x86_64 共享基准主机（kernel/CPU/RAM/磁盘详情已脱敏；
  每次运行的 `environment` 字段已脱敏）。
  单机 loopback HTTP，固定 pin；`warmup/warm/reopened` 与 offline core 分开。

公开归档（`docs/data/`）：

| 归档 | bytes | SHA-256 |
| --- | ---: | --- |
| `file-path-substring-candidates-10k-5ff64bb.results.json` | 734,704 | `10492dcaf7c6c64c10e1c0483180b8006a18901209c844e0189fa5a5d2fd4b0e` |
| `file-path-substring-candidates-100k-5ff64bb.results.json` | 774,473 | `b5d829a93764aae52ac973232f22b91d3b77f0c0f33e09f20c7b65eb9d014b04` |
| `file-path-substring-candidates-linux-v6.12-sched-5ff64bb.results.json` | 1,038,304 | `e111cdf0f2b13bf6ca5c4ea0930ed6f1fb9404044ea637946d8b882e22afd517` |
| `file-path-substring-candidates-git-special-5ff64bb.results.json` | 916,289 | `cead8e9fb1c9723b34b14b3e67674f1efeffda8b5faf0dbfa112c11b875f2c0b` |
| `file-path-substring-candidates-1m-5ff64bb.preflight.json` | 1,384 | `d671d50adfe2592d3919367c7fe276a266cb470bfca7fd5b6da956487abbf70d` |

## 2. 固定语义与生产路由契约

只读 legacy `GET /api/v1/files`（`V1Files`/`Store::search_files`）：

- 请求：必填 `path`；可选 `limit`（默认 100，clamp 1..500）、`offset`
  （0..10000，超过是 400 `bad_request`）、`snapshot_id`（出现时与已加载 pin
  字节级相等；错误 pin/空 pin 为 409 `snapshot_mismatch`，无 CURRENT fallback）。
- SQL：`SELECT path, lang, size, mtime FROM files WHERE path LIKE ?1 ESCAPE '\'
  ORDER BY path LIMIT ?2`，pattern 为 `%` + `escape_like(path)` + `%`。
- 语义：`%`/`_`/反斜线按字面；SQLite 默认 LIKE 只做 ASCII A-Z 大小写不敏感，
  不做全 Unicode casefold，不做 NFC/NFD normalization；匹配完整路径子串（不是
  basename/parent）；完整路径按 UTF-8 bytes BINARY 升序（`ORDER BY path`）；
  元数据是索引捕获的 `path,lang,size,mtime`，不是查询时磁盘 stat。
- 分页：`next_offset` 仅在 `has_more && returned>0 && offset+returned<=10000`
  时输出数值；`complete=false` 且 `next_offset=null` 是硬上限合法终态；
  空页必 `complete=true, next_offset=null`。
- legacy 响应不公开 work：报告 `work_availability.available=false`，
  `source=unavailable`，同时给独立 raw oracle `candidate_count`，不把
  unavailable 伪造成响应 work。HTTP 每个 request 的 `work` 记录为 `null`。
- 边界保持：`%/_/backslash` 字面、literal space/`+`、跨 slash、NFC/NFD
  严格区分、中文/emoji、相邻特殊路径、重复 basename、同名不同目录、空/短/
  长/无命中、case、offset 0/9998/10000/10001、limit default/clamp 均在冻结
  矩阵中覆盖。

## 3. 语料与冻结矩阵

- **synthetic 10k / 100k indexed files**：直接复用 #256 的固定 generator
  （`tools/bench-navigation-scale.py`，generator v1，seed `20261229`，
  `NAV.synthetic_path_for/synthetic_content_for/synthetic_mtime_for`）。
  实际规模是 **10,000 / 100,000 个 indexed files**（index manifest
  `symbols=30,000/300,000, refs=20,000/200,000`）。说明：#257 的符号梯子是
  “10k/100k indexed symbols”的 357/22,857 文件；本票按完整 #256 文件生成器
  实跑 10,000/100,000 个文件（索引事实逐文件与 raw SQLite 对拍），没有用
  文件数冒充其它指标，也没有混淆 #257 的符号阶梯。
- **Linux 公开 Git 切片**：`torvalds/linux` `v6.12` commit
  `adc218676eef25575469234709c2d87185ca223a` 的 7 个 `kernel/sched` 文件；
  真实 Git 仓库固定作者/日期生成 commit
  `99927b5bb967d2613fe5326286d2d08f6b47b4aa`，内容/hash/blob SHA-1 与
  #256 完全一致，共 7 files / 5,122 symbols。
- **真实特殊路径 Git A/B**：两个真实 commit（Windows-safe 路径变体
  A `fe070f50...` / B `7bb81c15...`；POSIX 含真实反斜线文件名变体
  A `b9a0c12dc74cf21f16f109bd593123dcee11624f` /
  B `018ec7b4f0de5eca9e9e2b1b6a707d7df2f16ada`；归档来自 POSIX 变体）：
  A=34 / B=36 files（POSIX）覆盖 `special/back\slash/a\b.c` 真实反斜线路径、
  NFC `café.c` vs NFD `cafe\u0301.c`、非 ASCII 大小写 `éclair.c`/`Éclair`、
  中文目录/文件名、emoji 目录/文件名、单/双空格相邻路径、`+`/`%`/`_`/
  相邻文件、重复 `dup.c` basename、同目录/不同目录、12 层 deep、rename
  old→new、B 新增 extra、同一 `same_path.c` 在 B 的内容/size/mtime 变化。
  harness 检查 Git `status --porcelain` before/after 为空且非 `.git` 工作树
  digest 不变；真实 Git 内容/路径/mtime 与 dirty 隔离进入报告并由 verifier
  校验。Windows 文件系统不能表示含 `\` 的文件名，所以 Windows 本地运行采用
  `windows-safe` 变体（仍保留字面反斜线查询预期 no-hit）；Linux 归档采用
  `posix-backslash` 变体并有真实反斜线命中。离线 verifier 对两个冻结变体
  均可校验。
- **冻结 query 清单**：synthetic 10k/100k 各 33 queries；Linux 10；
  special A/B 共 52（每代 26）。覆盖空/短/长 unique-hit、dense hit、
  zero hit、case、literal space/`+`/`%`/`_`/`\`、跨 slash、NFC/NFD、
  中文/emoji、相邻特殊路径、重复 basename、deep page offset
  9998/10000/10001、limit default/clamp 0/999、`complete/next_offset` 硬 cap。
  manifest 绑定 binary/repo commit/index_format/harness、corpus paths/metadata
  digest、generation pin/files 和 warmup/warm/reopened/offline repeat 配置；
  verifier 从冻结 fixture 重建完整清单并要求逐项相等，删 query/换 params 后
  即使重算 digest 也拒绝。

## 4. 基线与候选实现

### 4.1 生产 HTTP baseline 与离线 SQLite baseline work

每个 query 用真实 loopback `xref serve` 固定 pin 发 1 次 warmup + 20 次
measured warm（客户端整请求 wall），随后停止并重开新 server 进程跑 1 次
sequential reopened pass（明确不是每 query OS cold，单独 phase/summary），
捕获响应逐字段与独立 oracle 对拍。

同一只读 index 上用 Python `sqlite3` 只读连接执行同一 SQL（`?` 占位与
`?1/?2` 语义相同）测量 offline baseline：

- `EXPLAIN QUERY PLAN` 实测为 `SCAN files` + `USE TEMP B-TREE FOR ORDER BY`
  （每 query 记录完整 plan detail）；verifier 归一化后要求纯 `SCAN files`
  与 `USE TEMP B-TREE FOR ORDER BY`，拒绝 `SCAN/SEARCH ... USING INDEX` 或
  伪 plan；
- 实际 `progress_ticks`：`Connection.set_progress_handler(cb, 1)` 围绕一次完整
  execute/fetchall 计数；
- 实际 `vm_steps`：ctypes 加载本机 SQLite 库，只读 `sqlite3_open_v2` +
  `sqlite3_prepare_v2` + bind + step 完成，读
  `sqlite3_stmt_status(SQLITE_STMTSTATUS_VM_STEP)`；记录 Python 与 ctypes
  SQLite 版本；若库不可用则 `work_available=false` + reason，绝不伪造计数；
- verifier 用已验证的 full-scan plan 与该 generation 冻结的 files 行数推导
  保守下界：`progress_ticks` 及可用的 `vm_steps` 都必须 `>= files` 且
  `>= rows_returned`；这拒绝零匹配全表扫描的正值伪计数（如 10k/100k
  `s-files-no-hit-long` 的 1/1），不绑定不同 SQLite build 的精确 VM 步数，
  也不声称 digest 能证明任意计数真实性；原始实测计数保持归档原值；
- `sql_limit=offset+clamped_limit+1`、`rows_returned`（SQLite 返回行数，含
  lookahead）、`rows_sha256`（离线 SQL 构造的 payload 与 oracle/HTTP 相等）；
- offline baseline wall：1 warmup + 20 measured repeats，只测只读 execute+
  fetchall+payload 构造，不混 HTTP 时间；summary 从保存的样本重算。

### 4.2 唯一候选方案：内存字面 trigram + 精确过滤

从只读 SQLite 捕获的排序 path facts 在内存构建：

- `folded_paths`：UTF-8 bytes 做 SQLite ASCII 折叠表（只 A-Z→a-z，不折叠
  非 ASCII），与 SQLite LIKE 精确 parity；不做 Unicode fold/NFC/NFD；
- 每个 path 去重后的 3-byte trigram posting list（`array('I')`，升序 path
  索引）；记录 `unique_trigrams/posting_count/posting_bytes/path_bytes/
  folded_bytes/logical_bytes`（logical_bytes 是明确的紧凑表示模型，不等同于
  Python heap，另有实际进程 RSS delta）；`persistent_extra_bytes=0`；
- 查询：无 NUL 且 folded 查询 bytes 长度 >=3 时取查询所有不同 3-byte trigram，
  若任一 posting 缺失则候选集为空；否则按 `(posting长度,gram)` 选最稀 posting
  起点，对其它 posting 做二分成员检查得到交集（保持 path UTF-8 升序），再对
  候选逐条做完整精确过滤；`candidate_before_filter` / `posting_intersection_checks`
  / `exact_filter_checks` / `candidate_after_filter` 是实际执行计数；
- 无可用候选的短查询（UTF-8 bytes <3）和含 NUL 查询**保留原路径全表扫描
  fallback**，记录 `strategy=full_path_fallback` 与 `fallback_reason`；
- 过滤后完整匹配列表按 legacy 同一 limit/offset/next_offset/complete 规则切页；
  **任何候选必须完整 recall**，没有 `budget_exhausted`，不允许漏行；verifier
  逐项重算并拒绝减少 recall/伪 strategy/伪计数。

候选是不落盘的离线实验对象，不改 production route/cache/schema，不写捕获
数据库。

## 5. 独立 verifier 与安全输出

- **输出 guard / marker**：复用 #256 `ensure_outside_repo`；输出目录必须
  outside repo 且非 repo/祖先/root/home、路径组件无 symlink；新目录写专用
  `.openxref-file-path-candidates-output.json`（kind/schema/harness_sha256）；
  已存目录无 marker/坏 marker/错 kind/错 harness/symlink/hardlink 拒绝复用或
  `--force` 清理；report/preflight 用同目录独占临时文件 + fsync + replace，
  拒绝 symlink/hardlink/非普通目标。
- **公开 allowlist/脱敏**：仅白名单字段；递归字体字符串检查 private cloud
  地址、posix 私有路径、Windows drive 路径、自定义 marker、仓库/输出/home
  路径；归档通过自检。
- **独立 oracle 与候选重算**：verifier 从报告冻结 descriptor 重建 synthetic
  paths/metadata（#256 固定 generator），或在 Linux/special 中校验嵌入条目的
  固定 SHA/Git blob SHA/内容/mtime/Git commit/dirty/worktree 标志并重建 raw
  paths/metadata；不把 HTTP 当 oracle，也不信任报告注入的 raw facts。
  对每个 query 独立重算：
  - 全表 Python SQLite-LIKE 语义 oracle（ASCII fold、literal `%`/`_`/`\`、
    NUL 截断等价、NFC/NFD 不归一化、path UTF-8 字节排序、metadata/page 语义）；
  - HTTP capture 完整 payload、事件逐字段、status/outcome/partial/empty/
    complete/next_offset、body_bytes>0、有限 latency<=timeout、phase/seq/
    request_id 唯一性、summary 从事件重算；
  - baseline SQL `plan/sql_limit/rows_returned/rows_sha256/progress_ticks/
    vm_steps` 的类型、边界、纯 `SCAN files` + temp B-tree plan、由冻结
    generation files 行数推导的保守工作下界（`progress_ticks`/`vm_steps`
    `>= files` 且 `>= rows_returned`）、与 oracle 行数/payload 绑定、offline 样本 summary；
  - 候选 index 确定性计数、`CandidatePathIndex.query` 的 strategy/work/
    `candidate_after_filter`/full recall/rows_sha/oracle 分母与
    `candidate_recall`、offline summary、init/RSS/logical bytes 约束；
  - `recall_summary` 从每 query 重算；controls 的 route/params/generation/pin/
    anchor 一对一 canonical 绑定及 observed payload/digest/body>0/latency；
  - identity/build fingerprint、index/build/server 规模与资源、只读 index
    fingerprint 不变、Git dirty/worktree 不变、corpus 规模/路径/元数据摘要。
- 负控（测试覆盖并全部拒绝）：删 query/整类组、替换 params 并重算 manifest
  digest；减少 candidate recall/full_recall/candidate_after_filter/伪分母/
  budget_exhausted；错误 Unicode fold（把 `Éclair` 当命中 `éclair`）、排序/
  metadata/错页；body=0/超 deadline/负 latency/NaN/重复或克隆 request；
  baseline/candidate 伪计数（含真实 10k/100k `s-files-no-hit-long` 正值 1/1
  及 100 这类低于 full-scan 下界的伪正值）、伪 scan plan 与 summary 篡改；
  control clone/错 pin/错 anchor/body/latency/digest；identity/index/env/
  allowlist/私有路径；Git 条目/commit/dirty/raw facts；1M 伪造报告；旧
  tools/tests/`docs/data` bytes 不变。
- 测试：`tools/test_bench_file_path_substring_candidates.py` 17 tests，
  Windows 与 WSL Linux 均 **17 OK**；真实 Git/TCP special smoke、窗口/特殊
  路径、NUL 截断/literal `%`/`_`/反斜线/TAB/尾空格紧邻 NUL 的小真实 Git
  fixture（POSIX 11 路径；Windows-safe 8 路径）三方对拍、no CURRENT fallback
  （把 scratch `CURRENT` 改坏后固定 pin 仍 200、错 pin 409）均在测试中实跑。

## 6. 实测结果

以下为归档中的真实观测。HTTP 与 offline core 严格分开：**offline core 更快
不等于 HTTP/Web 更快**，本票不把离线数字冒充 Web/HTTP 改善。

### 6.1 构建、索引、server 与候选内存

| fixture | files / symbols / refs | index dir bytes | build wall (s) | build peak RSS (KB) | server warm RSS peak (KB) | reopened RSS peak (KB) | 候选 paths / trigrams / postings | 候选 logical bytes | 候选 init (ms) | 候选进程 RSS delta / peak (KB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | --- |
| synthetic 10k | 10,000 / 30,000 / 20,000 | 35,570,275 | 5.6583 | 78,544 | 25,092 | 24,680 | 10,000 / 1,591 / 191,595 | 1,621,098 | 22.9007 | +144 / 44,812 |
| synthetic 100k | 100,000 / 300,000 / 200,000 | 363,529,313 | 57.6180 | 571,468 | 105,888 | 105,632 | 100,000 / 1,627 / 1,917,009 | 15,301,918 | 244.9669 | +4,156 / 172,644 |
| Linux 7-file | 7 / 5,122 / 26,363 | 17,318,566 | 1.0775 | 45,324 | 11,920 | 11,580 | 7 / 51 / 128 | 4,306 | 0.0806 | +8 / 35,220 |
| special A/B (POSIX) | 34,36 / 33,35 / 20,23 | A 381,364 / B 384,707 | A 0.1234 / B 0.1185 | A 18,168 / B 18,424 | A 11,840 / B 11,940 | A 11,492 / B 11,484 | A 34 / 284 / 636；B 36 / 296 / 666 | A 23,276 / B 24,300 | A 0.1684 / B 0.1627 | A +48 / B 0 / peak A 32,408 B 32,836 |

说明：candidate `logical_bytes` 是紧凑表示模型（路径 bytes + folded bytes +
uint32 postings + model metadata + per-trigram model）；RSS delta 是 harness
进程在 candidate build 前后 `GetProcessMemoryInfo`(Windows) / `/proc/self/status`
(Linux) 的实际观测，包含分配器/GC 波动；两者都如实保存，不互相冒充。索引
额外持久 bytes=0（`persistent_extra_bytes=0`），未写 capture DB。

### 6.2 HTTP 与 offline core 汇总（warm measured，ms）

| fixture | HTTP warm p50 / p95 / max (n) | HTTP reopened p50 / p95 (n) | offline SQLite p50 / p95 / max (n) | offline candidate p50 / p95 / max (n) |
| --- | --- | --- | --- | --- |
| synthetic 10k | 1.306 / 8.191 / 10.001 (660) | 1.566 / 9.104 (33) | 0.411 / 8.052 / 10.039 (640) | 0.007 / 3.867 / 5.829 (640) |
| synthetic 100k | 12.111 / 20.985 / 36.186 (660) | 10.674 / 18.999 (33) | 7.023 / 16.696 / 25.970 (640) | 0.009 / 45.124 / 52.317 (640) |
| Linux 7-file | 0.321 / 0.515 / 0.688 (200) | 0.352 / 0.756 (10) | 0.009 / 0.014 / 0.081 (180) | 0.006 / 0.011 / 0.041 (180) |
| special A/B | 0.338 / 0.561 / 1.156 (1,040) | 0.455 / 0.812 (52) | 0.010 / 0.032 / 0.139 (1,040) | 0.005 / 0.012 / 0.048 (1,040) |

### 6.3 10k/100k 代表 query 对照（离线/HTTP 分开）

| query | 10k matches | 10k HTTP p50 | 10k SQL offline p50 | 10k cand offline p50 | 100k matches | 100k HTTP p50 | 100k SQL offline p50 | 100k cand offline p50 | 100k strategy |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `s-files-empty-all` | 10,000 | 1.666 | 0.515 | 1.590 | 100,000 | 12.202 | 7.160 | 17.391 | full_path_fallback |
| `s-files-empty-deep-9998-k1` | 10,000 | 7.932 | 8.049 | 1.614 | 100,000 | 19.245 | 14.987 | 17.819 | full_path_fallback |
| `s-files-short-a` | 520 | 1.624 | 0.389 | 1.612 | 5,010 | 12.231 | 6.195 | 18.797 | full_path_fallback |
| `s-files-short-nohit` | 0 | 1.158 | 0.283 | 1.583 | 0 | 11.229 | 5.216 | 16.509 | full_path_fallback |
| `s-files-unique-root` | 1 | 1.234 | 0.348 | 0.004 | 1 | 11.311 | 5.721 | 0.004 | trigram_candidate |
| `s-files-long-deep` | 0 | 1.230 | 0.291 | 0.012 | 0 | 9.427 | 5.928 | 0.013 | trigram_candidate |
| `s-files-dense-shared` | 200 | 1.697 | 0.431 | 0.133 | 2,000 | 13.120 | 6.337 | 1.580 | trigram_candidate |
| `s-files-dense-src` | 9,220 | 1.909 | 0.595 | 3.743 | 92,420 | 14.662 | 7.596 | 43.386 | trigram_candidate |
| `s-files-dup-basename` | 3 | 1.219 | 0.291 | 0.005 | 3 | 11.236 | 6.090 | 0.005 | trigram_candidate |
| `s-files-nfc` | 1 | 1.259 | 0.430 | 0.004 | 1 | 11.833 | 6.785 | 0.004 | trigram_candidate |
| `s-files-nfd` | 1 | 1.318 | 0.416 | 0.004 | 1 | 10.707 | 6.954 | 0.006 | trigram_candidate |
| `s-files-no-hit-long` | 0 | 1.103 | 0.287 | 0.004 | 0 | 8.802 | 6.093 | 0.006 | trigram_candidate |
| `s-files-default-limit` | 9,220（返回 100） | 1.903 | 0.592 | 3.852 | 92,420（返回 100） | 12.899 | 7.804 | 45.456 | trigram_candidate |
| `s-files-clamp-limit-999` | 9,220（返回 500） | 3.397 | 0.914 | 3.718 | 92,420（返回 500） | 14.213 | 8.021 | 44.353 | trigram_candidate |
| `s-files-hardcap-next-offset` | 10,000（返回 50） | 8.198 | 7.923 | 1.645 | 100,000（返回 200） | 19.345 | 14.970 | 17.427 | full_path_fallback |

匹配列是该 query 的完整匹配总数（不是页返回条数）；三行括号内为实际页
返回条数（`limit` 默认 100 / clamp 500 / hardcap offset 9950 仅余 50/200）。

完整 33/10/52 query 的逐 request 事件、HTTP/SQL/candidate 20 样本、EXPLAIN
plan、VM steps、progress ticks、rows、next_offset/complete、候选
before/after filter 与 recall 分母全在归档 JSON 中。代表性观测：

- **选择性/无命中/长子串**：`unique-root`/`long-deep`/`no-hit-long` 在 100k
  离线 SQL 约 5.7–6.1 ms（EXPLAIN `SCAN files` + temp B-tree，约 4.0e5–4.0e5+
  VM steps），trigram 离线核心约 0.004–0.013 ms；这是 offline core 的差距，
  **不是 HTTP/Web 改善**（同一 query 真实 HTTP 仍约 8.6–11.8 ms）。
- **dense/短/空/fallback**：`s-files-dense-src` 在 100k 有 92,420 匹配，
  trigram 候选 92,420（几乎全表）导致 Python 精确过滤 43.4 ms，慢于离线 SQL
  7.6 ms；空/短 query 走完整全表 fallback 约 16.5–18.8 ms（离线 SQL
  5.2–7.7 ms）；10k 的 `dense-src` 3.74 ms vs SQL 0.60 ms。候选实现没有为
  这些路径提供加速，`budget_exhausted` 从未用于偷换完整结果。
- **deep page**：`path=""` offset 9998/10000 的 HTTP/SQL 都在 ~8–20 ms（需要
  `limit+offset+1` 行与排序），候选完整 fallback ~1.6 ms（10k）/~17–20 ms
  （100k）；这是不同实现/数据结构的完整 recall 观测，不等于 HTTP 收益。
- **Recall**：10k 分母 106,839 / numerator 106,839；100k 分母 1,069,129 /
  numerator 1,069,129；candidate recall rate=1.0，32/32 个 200 query full
  recall（另 1 个 offset=10001 query 预期 400），`budget_exhausted_count=0`。
  Linux 分母 305/numerator 305，special 216/216，全部 full recall；NFC/NFD
  各自严格 1 条、大小写 `Éclair` 0 条、特殊字面 `%_`/`+`/空格/反斜线/中文/
  emoji 命中与 raw oracle、HTTP capture、离线 SQL、候选四方一致。
- **Work/计数**：baseline EXPLAIN 均为 `SCAN files` + `USE TEMP B-TREE FOR
  ORDER BY`；`vm_steps`/`progress_ticks` 是实际 SQLite 语句 step/进度观测
  （10k/100k 各 query 记录；例如 10k `unique-root` vm=40,027、ticks=40,028；
  100k `empty-all` vm=900,202、ticks=900,204；10k/100k `no-hit-long` 分别
  为 40,013/40,014 与 400,013/400,014），原始值保持归档；verifier 要求每个
  200 baseline query 的 plan 为纯 full scan 且 counts 不低于冻结 files 行数
  的保守下界（拒绝 1/1 或 100 等正值伪计数），未把 unavailable 伪造为计数；
  offset=10001 的 error query baseline/candidate 明确 `available=false`、
  计数字段 null/[]。
- **Git A/B 特殊路径**：POSIX 归档 A/B pin 不同；A `rename/old_name.c` 命中
  1、B 0；B `rename/new_name.c` 命中 2（含相邻 extra）；`same_path.c` 两侧
  命中 1 但 B size 158→212、mtime 变化；反斜线 `back\slash` 命中 2、
  `a\b` 命中 1；`a b` 命中 3、双空格 `a  b` 命中 1；Git dirty before/after
  均 false、worktree digest unchanged=true、commit 与 entries/blob SHA
  完全匹配冻结 fixture。

## 7. 结论与下一步取舍（允许负结论）

离线结果不是统一正收益：

1. **支持的小范围价值**：对长度 >=3 且 trigram 选择性的路径字面子串/无命中
   查询，内存 trigram 在 100k 离线核心可把近似常数扫描 wall 从约 6 ms 降到
   ~0.005–0.013 ms，且 100% full recall、顺序/metadata/page 完全一致。
2. **明显代价/负区间**：短 query、空 query、含 NUL query fallback 仍是全表
   Python 扫描；dense `src/` 候选接近全表且比 SQLite C 路径慢约 5–6 倍；
   100k 初始化 245 ms、logical 15.3 MB（实测 RSS delta ~4.2 MB），且每固定
   generation 需持有/刷新 candidate 结构；总体 offline p95 100k 反而从
   16.7 ms 变差到 45.1 ms。这些代价不能由少数 selective 查询掩盖。
3. **不能声称 HTTP/Web 改善**：真实 HTTP baseline 在 100k 仍约 p50 12.1 ms /
   p95 21.0 ms，候选只测了 offline core，没有改路由/cache；把 0.005 ms 当
   Web/HTTP 收益是不成立的。

因此本票建议**不在当前证据下直接把 legacy 子串切到 candidate 或引入持久
sidecar**；只有当后续线上/样本查询分布证明 selective 长子串或反复 no-hit
占比足够高、且能接受每代 ~245 ms/10–15 MB 初始化与缓存失效复杂度时，再由
单独小票评估 opt-in/缓存生命周期和端到端 HTTP/Web A/B（同时保留短/dense/
fallback 原路径）。本票不承接 production 适配。

## 8. 1M preflight（仅预检，未执行）

`file-path-substring-candidates-1m-5ff64bb.preflight.json` 记录
`files_requested=1,000,000`、`status="preflight_only"`、`executed=false`、
`allow_1m=false`、保守估算（disk 8,728,870,912 bytes、RAM 8,524,288 KiB、
candidate 规划内存 128,000,000 bytes）、环境检查
`disk_sufficient_estimate=true`、`ram_sufficient_estimate=false`（基于本机
已脱敏 RAM 上限的保守估计），blockers 包含 RAM 估算不足、preflight only
和必须显式 `--allow-1m` opt-in。没有生成/索引/查询任何 1M 文件，也没有
1M 查询/延迟数据。`run --fixture synthetic --files 1000000` 无
`--allow-1m` 只写 preflight.json、退出 2、不写 report.json；测试拒绝伪造 1M
报告。

## 9. 复现（输出必须在仓库外）

```bash
# synthetic 10k / 100k（真实 #256 路径生成器；归档命令）
python3 tools/bench-file-path-substring-candidates.py run \
  --fixture synthetic --files 10000 \
  --out "$HOME/file-path-candidates-10k" \
  --binary target/release/xref \
  --samples 20 --warmup 1 --reopened 1 \
  --offline-samples 20 --offline-warmup 1 --force
python3 tools/bench-file-path-substring-candidates.py run \
  --fixture synthetic --files 100000 \
  --out "$HOME/file-path-candidates-100k" \
  --binary target/release/xref \
  --samples 20 --warmup 1 --reopened 1 \
  --offline-samples 20 --offline-warmup 1 --force
# Linux 7-file 公开 Git 切片（--linux-slice-dir 指向公开 7 文件目录）
python3 tools/bench-file-path-substring-candidates.py run \
  --fixture linux --linux-slice-dir "$HOME/linux-v6.12-sched-slice" \
  --out "$HOME/file-path-candidates-linux" \
  --binary target/release/xref \
  --samples 20 --warmup 1 --reopened 1 \
  --offline-samples 20 --offline-warmup 1 --force
# 真实 Git A/B 特殊路径 smoke（POSIX 自动含真实反斜线路径；Windows 安全变体）
python3 tools/bench-file-path-substring-candidates.py run \
  --fixture special \
  --out "$HOME/file-path-candidates-special" \
  --binary target/release/xref \
  --samples 20 --warmup 1 --reopened 1 \
  --offline-samples 20 --offline-warmup 1 --force
python3 tools/bench-file-path-substring-candidates.py preflight --files 1000000
python3 tools/bench-file-path-substring-candidates.py verify \
  --report docs/data/file-path-substring-candidates-10k-5ff64bb.results.json \
  --expect-binary-sha256 d285ebcb5dfcbd7f23e7a6ab54d647b61942f6222f688b4f706d315bf97a2a0d \
  --expect-commit 5ff64bba277dca20ed3847d1d3c3d84f027dcacc
python3 tools/test_bench_file_path_substring_candidates.py -v
```

CI 在 `.github/workflows/ci.yml` package job 新增上述测试步骤
（`XREF_BIN="$PWD/target/release/xref" python3
tools/test_bench_file_path_substring_candidates.py -v`），与既有 benchmark
harness 接线一致；工具/测试本身为跨平台 Python，已在 Windows 与 WSL Linux
本地全通过。1M 仅 preflight；生产代码未修改。
