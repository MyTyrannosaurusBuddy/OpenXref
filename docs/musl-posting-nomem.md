# musl 大规模 posting 构建 `SQLITE_NOMEM` 合成复现与资源边界（#142）

范围：仅诊断与测量。本文只使用公开合成数据、匿名聚合计数、固定 SQLite/编译选项与
资源数据；不读取、不依赖、不外传真实 #140 索引、企业源、私有路径或部署参数。未修改
生产代码、索引 schema 或发布配置。

## 1. 背景与已确认事实

- 授权环境 #140 验收时的公开聚合规模：103,033 files、19,139,032 refs；同 SHA 的开发
  端 musl 静态构建两次在 `rebuild_ref_occurrence_keys` 出现 SQLite error code 7
  (`SQLITE_NOMEM`)，static-gnu 构建完成；先前同库/同 SQL/同事务的 glibc 与 musl
  harness 对照中，glibc 事务成功、musl 在第二条 posting SQL (`stmt2`) 返回 code 7。
- 现有 `Store::rebuild_ref_occurrence_keys`（`crates/xref-index/src/store.rs`）在一个
  显式事务中依次：
  1. `DELETE FROM ref_occurrence_keys` → `stmt1` (`INSERT OR IGNORE ... SELECT ...
     ref_targets/refs/files/document_coverage`，默认可见性规则)
  2. `DELETE FROM ref_origin_occurrence_keys` → `stmt2` (`WITH origins(...) ...
     GROUP BY o.origin, t.symbol_id, r.file_id, f.path, r.start_byte, r.end_byte`)
  3. 写 `ref_occurrence_keys` / `ref_origin_occurrence_keys` 两个 meta marker → `COMMIT`。
- `Store::create` / `Store::open_rw` 当前显式设置 `PRAGMA temp_store=MEMORY`
  （`store.rs`）；SQLite 编译选项包含 `SYSTEM_MALLOC`、`TEMP_STORE=1`、
  `MALLOC_SOFT_LIMIT=1024`、`DEFAULT_CACHE_SIZE=-2000`、`DEFAULT_PAGE_SIZE=4096`。
  rusqlite 0.43.0 bundled SQLite 版本实测为 `3.54.1`。
- 公开 probe 的 `PRAGMA temp_store` 实测在 gnu/musl 均为 2 (`MEMORY`)，SQLite 编译
  选项清单在 gnu/musl 两个目标上完全一致（除平台 libc/target 本身外，对照只改一个
  因素）。

## 2. 公共合成探针与驱动脚本

- 探针：`crates/xref-index/examples/posting_rebuild_probe.rs`（crate example）
  - 仅创建全新 scratch SQLite DB（已有普通文件/DB/符号链接路径均拒绝覆盖，悬空
    符号链接也通过 `symlink_metadata` 拒绝），复用生产 `SCHEMA` 并插入确定性合成
    `files/symbols/refs/ref_targets/document_coverage`；不打开任何既有 index、工作区、
    `CURRENT` 或真实数据。
  - 固定 seed/LCG、固定行数、默认 `coverage=mixed`（`ctx-a`/`ctx-b` 覆盖交替、refs
    按 `l1`/`ctx-a`/`ctx-b` 轮转，迫使 `stmt2` 走多 origin + L1 fallback 的
    `GROUP BY`/排序路径）；低/高规模可复现。**支持的 fixture 约定收窄为
    `--targets == --refs`**：每个 ref 恰好一个唯一 rank-0 target 行；不匹配直接非零
    拒绝（修复原 `targets>refs` 只插部分行却上报参数行数的缺口）。
  - 输出可审计 digest：`schema_digest_blake3`、`sql_digest_blake3`、
    `spec_digest_blake3`（参数/schema/SQL 摘要；保留 v2 公式值以兼容既有记录，明确
    命名为 spec 而非实际数据摘要）、`fixture_row_counts`（prepare 时由实际表行计数的
    确定性逻辑计数）与 `fixture_content_digest_blake3`（对 files/symbols/refs/
    ref_targets/document_coverage 全列按主键排序的规范化类型/长度/内容 BLAKE3；
    跨 gnu/musl/temp_store 变体必须相同）。同时记录每阶段（begin/delete/stmt1/
    delete/stmt2/meta/commit）ms、总 wall、SQLite `sqlite3_status64` memory
    highwater/current、`/proc/self/status` `VmPeak/VmSize/VmHWM/VmRSS`、VMA/maps
    peak（带尺寸桶）及 `maps_before/after`、进程实际错误阶段/primary+extended
    code/message、事务 committed/auto-rolled-back/rolled-back 状态、rollback/
    autocommit 判定、posting 行数与 meta marker、事务失败后同进程/独立进程持久态、
    `/proc/sys/vm/max_map_count`、overcommit、cgroup memory 上限与
    `RLIMIT_AS/DATA/RSS`。
  - 支持 `--prepare-only` 生成单文件 checkpoint 后的确定性合成 fixture：生成事务内
    写入 `probe_fixture_version=3` / `probe_fixture_spec_digest` 后立即计算实际
    row counts + content digest 并核对期望 spec 行数，再写入
    `probe_fixture_content_digest` / `probe_fixture_row_counts`；`--rebuild-only` 先在
    read-only 连接核验版本/spec digest/实际行计数/实际内容 digest（删除一行、改一行
    值、改参数 targets 均非零拒绝）后才打开副本重放生产 reset + 两条 posting SQL
    事务（独立副本，不改 seed fixture）；`--verify-only` 在全新进程 read-only 打开
    DB 做同样完整性核验并报告持久 posting/meta 状态，且拒绝非合成 fixture/符号链接。
    `--temp-store memory|file|default` 用于单因素对照，默认 `memory` 保持生产行为。
  - 证据版本说明：§4 的 16M/10M/3M/1.5M/500k 结果由 v2 fixture 生成并保留（按复审
    要求不重跑大规模）；v3 仅增加 targets==refs 约束、实际行计数/内容 digest 校验、
    spec 字段命名与符号链接保护，`targets==refs` 时同一 seed/参数的 fixture 行内容与
    spec digest 公式不变。
- 驱动脚本：`tools/repro-musl-posting-nomem.sh`
  - Linux 上先做 preflight：磁盘可用空间、`MemAvailable`/`MemTotal`、估算 wall 时间、
    `vm.max_map_count`/overcommit、rust/cargo/python3/sha256sum/musl target/linker；
    `--targets != --refs` 在 preflight 即非零拒绝。
  - 每次运行在 `--scratch-dir`（或新 mktemp base）下用 `mktemp -d` 建唯一 `run.XXXXXX`
    子目录；只复用 base 下已构建的 gnu/musl probe 二进制，所有 DB/JSON/日志都写入
    新 run 子目录，复制目标先检查不存在且非符号链接再独占复制；prepare 非零/非
    `prepared` 立即退出、不继续 copy；脚本不删除任何文件/scratch、不修改 sysctl、
    不触碰任何真实索引。
  - 每次运行先执行小规模安全负控（10 refs tiny fixture）：已有普通文件 sentinel、
    已有 probe DB、symlink sentinel（写/verify 两次）、`targets!=refs`、删除一行
    ref+target 篡改、同计数改行值篡改——全部必须非零拒绝且 sentinel/DB main 文件
    sha256 readback 不变；随后固定矩阵：1000 refs gnu/musl 低规模成功正控 →
    prepare 一份 fixture → 独立副本 rebuild-only：gnu `MEMORY`、musl `MEMORY`、
    musl `FILE` → 每个变体全新进程 `--verify-only`；所有 probe/verify 的退出码
    必须为 0。
  - 严格矩阵断言：每个变体实际 `target_env`（gnu/musl 匹配对应二进制位）、
    `mode`、schema_version/fixture_version、`sqlite_version == 3.54.1`、完整
    `compile_options` 与 prepared 完全一致且包含 `SYSTEM_MALLOC`/`TEMP_STORE=1`/
    `MALLOC_SOFT_LIMIT=1024`/`DEFAULT_CACHE_SIZE=-2000`/`DEFAULT_PAGE_SIZE=4096`/
    `THREADSAFE=1`、实际 `PRAGMA temp_store`（MEMORY 变体=2、FILE 变体=1）、
    schema/SQL/spec/content digest 与 `fixture_row_counts` 全一致；任何错目标/错
    pragma/错编译选项/错 digest/verify 非零均使脚本非零退出，不会打印有效复现结论。
    支持 `--require-max-map-count N` 仅做 preflight 校验（不自动改内核参数）。

## 3. 合成实验环境与预检

- 环境：Linux 6.18 WSL2 / Ubuntu 24.04.4 LTS，x86_64，16 vCPU，`MemTotal` 7.8 GiB
  （`MemAvailable` 7.2 GiB），独立 scratch 盘可用 ≥ 800 GiB，gcc 13.3.0，glibc 2.39，
  `musl-gcc`，rustc/cargo 1.99.1；`overcommit_memory=0`，`cgroup memory.max=max`，
  `RLIMIT_AS/DATA/RSS=unlimited`。所有运行在独立 scratch，无其他服务共享。
- 为对照标准 Linux 默认 `vm.max_map_count=65530`，在该隔离 WSL VM 中测试前将默认值
  1048576 设为 65530（仅本机隔离实验环境，脚本不修改 sysctl）。
- 受控小规模复现另在独立隔离 VM 将 `vm.max_map_count` 临时设为 `150`（仍高于进程
  基线 ~16 maps），只降低该单一限额；其余环境、二进制、seed、SQL、digest 不变。
- 复现实验前预检（无真实 #140 数据）：低规模 1000 refs 双成功；500k/1.5M/3M/10M
  fixture 生成前按行数线性估算磁盘/内存并确认可用；全部使用新 DB 路径，无覆盖/删除。

## 4. 结果（公开合成、固定 digest）

### 4.1 低规模正控（1000 refs，coverage=none，seed=142）

spec digest：`57e9901b4b318855e6b3d63519f45bc5532924293379a696a5c9c3f5a2c9a636`
（gnu/musl 相同）。SQLite 3.54.1，`temp_store=2`，`max_map_count=65530`。

| env | status | postings (default/origin) | rebuild wall | sqlite highwater | VmHWM | maps peak |
|---|---|---|---:|---:|---:|---:|
| gnu | ok / committed | 1000 / 1000 | 1.69 ms | 794,000 B | 5.4 MiB | 36 |
| musl | ok / committed | 1000 / 1000 | 3.53 ms | 794,008 B | 3.4 MiB | 23 |

### 4.2 受控 VMA 限额单因素对照（500k refs，mixed，**max_map_count=150**）

spec digest：
`5c0ea5fa72cd898052e63e92e40dfd4248de4d04665c1c88f81859dfa1f19178`（同一份 prepared
fixture、同一 SQLite 3.54.1/编译选项/seed/SQL；只改 target libc 或 temp_store）。

| case | status | error stage/code | transaction | postings | sqlite highwater | VmHWM | maps peak (限制) |
|---|---|---|---|---|---|---:|---:|---|
| musl + `MEMORY` | **sqlite_nomem** | `stmt2` / code 7, ext 7, `out of memory` | `rolled_back_on_error`（事务已自动回滚，无显式 ROLLBACK 可做；未提交） | 0 / 0；meta marker 0 | 75,485,288 B (~72.0 MiB) | 101,100 KB (~98.7 MiB) | **150 == 150** |
| musl + `FILE` | ok | — | committed | 333,333 / 666,667 | 10,254,200 B (~9.8 MiB) | 13,576 KB (~13.3 MiB) | 22 |
| gnu + `MEMORY` | ok | — | committed | 333,333 / 666,667 | 75,485,280 B (~72.0 MiB) | 94,192 KB (~92.0 MiB) | 37 |

- `musl + MEMORY` 失败时 VMA peak 直方图（150 个）：`<64K:35, 64-128K:23,
  128-256K:32, 256K-1M:56, 1M-64M:4`；VMA peak 恰好等于 `max_map_count=150`，而
  RSS/VmHWM 仅 ~99 MiB、SQLite highwater 仅 ~72 MiB，远低于机器可用 7.2 GiB
  且 cgroup/RLIMIT/overcommit 检查无外部内存压力 → 这是 SQLite 内部 malloc 返回 NULL
  的 `SQLITE_NOMEM`，不是进程/主机真正物理 OOM。
- 同进程错误前 `maps_after_statement=150` 仍饱和，故同进程事后 `open_rw` 无法再 mmap
  新映射；随后在独立新进程用 `--verify-only` 打开磁盘 DB 验证
  `ref_occurrence_keys=0, ref_origin_occurrence_keys=0`，两个 posting meta marker 均为
  0，合成 fixture marker 仍为 1 → 失败事务没有残留半成品 posting/marker，满足原子性。
- 同一限额下 gnu 使用 brk/arena 类分配，maps peak 仅 37，`MEMORY` 正常 committed；
  musl 改用 `FILE` 后 SQLite highwater 降约 7.4x、maps peak 降至 22，正常 committed。
  单因素切换 `temp_store` 或 target libc 均改变失败结果，且 gnu 与 musl FILE 的行数
  完全一致（333,333 / 666,667）。

### 4.3 标准 Linux `max_map_count=65530` 合成规模扫描（mixed，seed=142）

以下所有行均为独立 fresh 副本 `--rebuild-only`，`temp_store=MEMORY`，SQLite 3.54.1，
同一生产 SQL；digest 对每个规模固定（跨 env/变体相同）。

| refs | env / temp_store | status | postings (default/origin) | rebuild wall | stmt1 / stmt2 | sqlite highwater | VmHWM | maps peak | spec digest (短) |
|---:|---|---|---|---:|---:|---:|---:|---:|---|
| 500,000 | gnu / MEMORY | ok | 333,333 / 666,667 | 3.38 s | 1.28 / 1.92 s | 75,485,264 B | 94,196 KB | 38 | `5c0ea5fa72cd8980` |
| 500,000 | musl / MEMORY | ok | 333,333 / 666,667 | 4.27 s | 1.55 / 2.55 s | 75,485,272 B | 96,164 KB | 246 | `5c0ea5fa72cd8980` |
| 1,500,000 | gnu / MEMORY | ok | 1,000,000 / 2,000,000 | 13.20 s | 5.45 / 7.19 s | 222,214,952 B | 269,416 KB | 43 | `30575d82265760bd` |
| 1,500,000 | musl / MEMORY | ok | 1,000,000 / 2,000,000 | 16.41 s | 6.66 / 9.24 s | 222,214,960 B | 279,004 KB | 4,387 | `30575d82265760bd` |
| 1,500,000 | musl / FILE | ok | 1,000,000 / 2,000,000 | 14.36 s | 6.28 / 7.61 s | 22,358,864 B | 27,148 KB | 29 | `30575d82265760bd` |
| 3,000,000 | musl / MEMORY | ok | 2,000,000 / 4,000,000 | 36.44 s | 14.69 / 20.68 s | 442,329,672 B | 553,456 KB | 12,698 | `c7f7b90995cd2ae5` |
| 10,000,000 | musl / MEMORY | ok | 6,666,666 / 13,333,334 | 170.21 s | 67.09 / 100.21 s | 1,519,335,920 B | 1,833,824 KB | 42,531 | `f6b0309b789f8cce` |
| 16,000,000 | musl / MEMORY | **sqlite_nomem** (`stmt2`, code 7, ext 7, `out of memory`) | 0 / 0（未提交；`rolled_back_on_error`） | 256.59 s | 114.59 / 142.00 s | 2,462,155,608 B (~2.29 GiB) | 2,931,476 KB (~2.80 GiB) | **64,876** (limit 65,530) | `8af09dab7779b3f8` |

- 观察：gnu 在 `temp_store=MEMORY` 下 maps peak 基本恒定（36–43 个，随分配走
  brk/arena）；musl mallocng 使用大量独立 mmap/meta 映射，`maps peak` 随排序/临时
  B-tree 规模快速增长：500k→246、1.5M→4,387、3M→12,698、10M→42,531，并在
  **16M refs、标准 Linux 默认 `max_map_count=65530` 下自然复现 `stmt2`
  `SQLITE_NOMEM`**：maps peak 64,876（直方图 `<64K:64,565, 64-128K:302,
  128-256K:1, 256K-1M:4, 1M-64M:3, >64M:1`，共 64,876）；语句错误后 sorter 内存
  释放使 maps 回落到 5,800，RSS 回落；SQLite highwater 2,462,155,608 B（~2.29 GiB），
  VmHWM 2,931,476 KB（~2.80 GiB），仍远低于 7.2 GiB 可用内存，cgroup/RLIMIT/
  overcommit 无限制；事务 `rolled_back_on_error`，同进程 + 独立路径（`post_close_open_ok=true`）
  验证 postings 0/0、两个 posting meta marker 0/0（fixture marker 保留）。14 行
  spec digest 为 `8af09dab7779b3f8e19161cb367f31fac4cc4293ffd04b9a8e9409fcef1d7215`
  （prepare 阶段 426.03 s；`stmt2` 在累计 highwater ~2.29 GiB 处失败）。
- 该 16M 自然失败与受控 `max_map_count=150` 的 500k 失败签名一致（`stmt2` /
  SQLITE primary+extended code 7 / `out of memory` / VMA 数逼近 `max_map_count` /
  无物理内存限制压力），并与 #140 的 19.1M refs 失败规模同量级；但 #140 当时未记录
  进程 VMA 计数/失败调用栈，因此本票仍只把它作为高置信可复现边界，不把合成实验
  直接宣称成真实语料唯一根因。
- `temp_store=FILE` 在 1.5M 时把 musl highwater 从 222 MB 降到 22 MB（10x）、maps
  peak 从 4,387 降到 29，并保持相同 postings 与 spec/SQL digest。

### 4.4 16M 同规模单因素对照（默认 `max_map_count=65530`）

同一份 16M prepared fixture（spec digest
`8af09dab7779b3f8e19161cb367f31fac4cc4293ffd04b9a8e9409fcef1d7215`）的独立副本；
`gnu + MEMORY` 与 `musl + FILE` 在 16 vCPU 上并发运行（共享主机 CPU/盘 IO，因此下
两行 wall 仅作量级记录，不作严格性能比；资源/行数/失败签名是确定的）。

| 16M case | status | postings (default/origin) | rebuild wall | stmt1 / stmt2 / commit | sqlite highwater | VmHWM | maps peak |
|---|---|---|---:|---:|---:|---:|---:|
| gnu + MEMORY | ok / committed | 10,666,666 / 21,333,334 | 340.95 s | 155.98 / 178.70 / 6.27 s | 2,462,155,600 B (~2.29 GiB) | 2,807,412 KB (~2.68 GiB) | 131 |
| musl + FILE | ok / committed | 10,666,666 / 21,333,334 | 332.72 s | 168.73 / 158.27 / 5.72 s | 197,738,208 B (~188.6 MiB) | 224,264 KB (~219.0 MiB) | 130 |

- 相同 16M/digest/default limit 下：只改 target libc（musl MEMORY vs gnu MEMORY）得到
  失败 vs 成功；只改单因素 `PRAGMA temp_store`（musl MEMORY vs musl FILE）得到失败 vs
  成功，且 FILE 将 SQLite highwater 从 ~2.29 GiB 降至 ~188.6 MiB（约 12.4x）、VmHWM
  从 ~2.80 GiB 降至 ~219 MiB（约 12.5x）、maps peak 从 64,876 降至 130，并产出与
  gnu 完全相同的 10,666,666 / 21,333,334 posting 行数；独立 `--verify-only` 验证
  gnu 与 musl FILE 成功态的 postings/meta marker 持久一致，且失败态为 0/0、marker 0/0。
- 这组同规模单因素对照 + 受控 limit=150 小规模复现共同把边界收窄到 musl 分配器
  VMA 占用与 `temp_store=MEMORY` 组合；#140 真实语料的 VMA 计数/调用栈仍未测得，
  因此不把它上升为“唯一已证根因”。

### 4.5 公共工具加固与可复现负控（probe fixture v3 / script）

按复审要求保留 §4 的大规模证据，不重跑 16M；对公共工具做小规模端到端加固验证：

- **fixture 完整性**：`--targets != --refs` 在脚本 preflight 直接 exit 2，probe 自身也
  非零拒绝（如 `--refs 10 --targets 31` 不创建 DB）。prepare 在生成事务内核对实际
  逻辑 row counts（files/symbols/refs/ref_targets/document_coverage）并写入实际
  content digest；rebuild/verify 先在 read-only 连接重算实际 counts/content digest
  与 marker 对比。
- **篡改/覆盖/符号链接 sentinel 负控**（脚本每次自动跑 tiny 10-ref fixture）：
  - 已有普通文件 sentinel、已有 probe DB、symlink sentinel（写入与 `--verify-only`
    两次）、`targets!=refs`、删除一行 ref+target（marker 不改）、同计数修改一行
    `refs.line` 值——全部非零拒绝；sentinel/DB main 文件执行前后 `sha256sum` 相同；
  - 脚本输出 `safety_negative_controls=ok ... (sentinel hashes unchanged)`。
- **重复运行 readback/hash**：同一 `--scratch-dir` 连续执行两次 `--refs 1000`，脚本
  分别创建不同 `run.XXXXXX` 目录；第一次 run 目录下 63 个文件（DB/JSON/log）的
  sha256 清单在第二次运行后完全一致（无覆盖/删除）。
- **严格矩阵断言与错 target 负控**：
  - 正常 `--refs 1000`（默认 `max_map_count=1048576`）脚本 exit 0：低规模 gnu/musl
    正控 committed（1000/1000，spec digest `57e9901b…`）、prepared（spec
    `27e217c2…`、content `063e14d4…`、counts 与参数一致）、三个变体 postings
    666/1334、三个 verify-only rc=0 且 postings/markers 与承诺一致；
  - 受控 `max_map_count=150` + `--refs 500000` 脚本 exit 0 并打印 reproduced：
    gnu MEMORY ok（postings 333333/666667，maps 37，highwater 72.0 MiB，RSS 92.1 MiB）、
    musl MEMORY `stmt2` code 7（`rolled_back_on_error`，postings/meta 0/0，maps
    150/150，highwater 72.0 MiB，RSS 99.0 MiB）、musl FILE ok（postings 相同，maps
    23，highwater 9.8 MiB，RSS 13.4 MiB）；verify-only：成功态 postings/markers 一致、
    失败态 0/0，全部 rc=0；schema/SQL/spec/content digest 跨变体一致，spec digest
    保持 `5c0ea5fa…`；
  - 把 GNU 编译的 probe 放到 MUSL 路径/路径互换后运行脚本：非零失败（exit 1，
    `AssertionError ('control-musl', 'wrong target_env', 'gnu')`），不会输出有效
    RESULT；实际 `temp_store`、完整 `compile_options`、SQLite 版本、digest、
    verify-only rc 均由脚本断言，任一不符同样非零退出。

## 5. 后续最小修复策略与验收建议

本票只做诊断，不混入生产/schema 改造；建议拆独立实现票，按以下顺序验证：

1. **最小候选（优先）**：去掉 `Store::create/open_rw` 对 `PRAGMA temp_store=MEMORY`
   的无条件强制（或在 posting rebuild 事务前显式使用 `PRAGMA temp_store=FILE`/默认
   compile-time `TEMP_STORE=1`），让 `stmt2` 的 `GROUP BY` sorter 走 SQLite 外部
   merge/temp file，限制内存与 VMA 数；需要保留临时目录/磁盘配额与清理策略。
   - 验收：同一合成 mixed/多 origin/coverage 数据（含 L1 fallback 隐藏/显式路径）上，
     `gnu/musl` 均 commit；posting 行集/列值与当前实现逐行逻辑 oracle 相等（默认视图
     + 每个 origin 的 `ref_occurrence_keys` / `ref_origin_occurrence_keys`），旧快照
     无 marker 时仍走原 bounded fallback/兼容路径；失败注入（VMA 限额、磁盘/错误中断）
     时事务不提交、posting 与 meta marker 全为 0、失败时 `CURRENT` 不变（staged
     generation 原子发布，不 flip、不写旧 generation）；性能回归需记录墙钟、
     `VmHWM`、`VmPeak`/maps peak、SQLite highwater、temp 文件峰值/IO、查询计划仍走
     PK（不得退化到全表 scan），并在合成 10k→100k/百万级规模对拍。
2. **若 `temp_store=FILE` 的磁盘/性能不可接受**：拆有界 batching/外部排序子票
   （按 origin/符号/路径范围分批插入或按 PK 有序游标分块），明确每批事务属于同一
   staged generation 的最终原子发布边界，失败时整批/整 generation 丢弃且 `CURRENT`
   不变；保持逻辑 posting oracle、错误/恢复、兼容（旧 marker 缺失时 rebuild 指引）、
   查询计划与性能回归验收。不得以“部分 posting 可用”冒充完整快照。
3. **短期限制（workaround，不是修复）**：在大规模 (#140 量级) posting rebuild 上
   短期仅支持 static-gnu。适用条件/限制：使用现有 static-gnu 构建并在具备足够内存
   的授权环境运行（#140 公开聚合实测峰值 RSS 约 4.4 GB、高水位约 3.94 GB）；该
   workaround 未修复 musl 在 `temp_store=MEMORY` + 有限 `max_map_count` 下的分配
   模式问题，musl 在较低规模/充足 VMA 限额下仍可成功（见 500k/1.5M/3M/10M 合成
   结果），不能据此宣称 musl 已修复或可无限扩展。任何 `temp_store` 变更都需先按
   第 1 条验收后再发布，不把 workaround 当作根因修复。

## 6. 未测因素与限制

- 未读取/重跑真实 #140 索引或企业源；未在授权环境重新采集 #140 的 `/proc/self/maps`
  峰值、失败分配调用栈、完整 19.1M 规模行为；因此以上为公开合成受控证据与边界收窄，
  不是对真实语料唯一根因的声明。
- 对照覆盖同一 SQLite 3.54.1/相同 compile options（`SYSTEM_MALLOC`/`TEMP_STORE=1`/
  `MALLOC_SOFT_LIMIT=1024` 等）与 gnu 2.39 vs musl 静态工具链；未遍历不同内核、
  `max_map_count`、overcommit、其他 allocator/ASAN 或远端工具链版本差异。
- 最大实测规模为默认 `max_map_count=65530` 的 16M mixed refs（本地 7.8 GiB WSL2；
  自然复现 musl `stmt2` NOMEM，生成 fixture 426 s、rebuild 256.6 s）；未继续扩大
  到真实 #140 的 19.1M refs 或更高；未修改 schema、生产代码、部署/发布配置，也未
  实现上述修复策略。
- 大规模 §4 证据由 probe fixture v2 采集并保留；v3 增加实际行计数/content digest
  完整性校验、`targets==refs` 约束、符号链接保护与 spec digest 命名（保持 v2 公式
  值），未重跑大规模，仅在 10/100/1000/500k 规模做正负控。

## 7. 复现命令

```bash
# 仅公共合成数据；Linux x86_64/aarch64，需要 cargo/rustc/rustup musl target/musl-gcc/python3
bash tools/repro-musl-posting-nomem.sh --refs 500000 --require-max-map-count 65530

# 受控小规模 NOMEM 复现（仅在隔离 VM/容器把 vm.max_map_count 设为 150；脚本不会改 sysctl）
bash tools/repro-musl-posting-nomem.sh --refs 500000 --require-max-map-count 150

# 直接运行 example（示例，两个 target 分别构建）
cargo build --release -p xref-index --example posting_rebuild_probe \
  --target x86_64-unknown-linux-musl
target/x86_64-unknown-linux-musl/release/examples/posting_rebuild_probe \
  --db /tmp/openxref-142-musl.sqlite --refs 500000 --targets 500000 --files 10000 \
  --symbols 64 --coverage mixed --seed 142
```

脚本默认不删除任何 DB/JSON/scratch；每次运行在 `scratch_base` 下新建唯一
`run.XXXXXX`，先自动执行安全/篡改负控并输出 `safety_negative_controls=ok`，结束时
打印 `scratch_base=...` / `run_dir=...` 路径供人工检查或明确清理。

## 8. 生产接入进展（#145）

- `Store::rebuild_ref_occurrence_keys` 现在仅在 posting rebuild 作用域内：读取调用者
  实际 `PRAGMA temp_store` → 若原设置已是 `FILE` (1) 不发生切换、直接重建并保留
  调用者任意 TEMP schema；否则在变更 temp_store 前检查 TEMP schema，只允许丢弃
  已知且为空的内部 scratch（`enclosing_plan`/`merge_plan`，要求共享 DDL 常量、
  `PRAGMA temp.table_info` 的列名/类型/NOT NULL/PK/default 与规范化
  `temp.sqlite_master.sql` 定义/额外约束、无额外 index 均精确匹配），存在任意
  caller TEMP table/view/index/trigger、同名同列但 schema 不同、非空内部 scratch
  或额外约束时不动 pragma/不写 posting 返回明确错误 → 事务开始前切到 `FILE` (1)
  并校验实际值 → 以原有单事务 SQL/marker 完成
  重建 → 无论成功或失败均恢复调用者实际原设置（0/1/2）并校验；SQLite 错误带
  posting stage 上下文传播，事务 rollback 不提交部分 posting/marker。全局
  `Store::create/open_rw`、reader 与其他构建阶段策略未变。
- 新增验证：
  - `store.rs` 单测：FILE pragma 生效/恢复（0/1/2）、成功提交、失败回滚且 marker/
    posting 无残留、SQLite trigger 错误带上下文传播；caller TEMP table/view/trigger
    在非 FILE 设置下拒绝且不改 TEMP/schema/pragma/postings，在已为 FILE 时保留；
    空的内部 `enclosing_plan`/`merge_plan`（精确 DDL/类型/PK/NOT NULL/default/无额外
    constraint/index）可丢弃；非空、同名同列但类型/default 不同或额外 CHECK 约束的
    空表均拒绝且不改状态。
  - `pipeline.rs` 单测：新索引与 staged 增量（parent generation 上的 build）在
    posting rebuild 注入失败后 `CURRENT` 不变、旧代文件/搜索/postings marker 可读，
    重试成功。
  - `tests/posting_rebuild_production.rs`：真实 Git A/B + 两 origin SCIP + 合成
    多 origin/同坐标多 target/L1 fallback/coverage + 旧缺 `ref_origin_occurrence_keys`
    table/index/marker 的 staged upgrade；生产 FILE 结果与 MEMORY 参考逐行 posting
    digest 一致、默认/显式 origin/未知 origin/L1 fallback 逐页一致、PK/列/查询计划
    不变、旧只读索引仍可读/未修改。
- 真实生产路径公共合成 500k mixed（`tests/posting_rebuild_production_scale.rs`，
  预检环境：隔离 WSL2 16 vCPU / `MemTotal` 7.8 GiB / `MemAvailable` 7.0 GiB /
  `/dev/sdd` 可用 ~854 GiB / `vm.max_map_count=1048576` / `overcommit=0` /
  `RLIMIT_AS=unlimited`；临时存储位置为独立 scratch 下 `sqlite-tmp`
  （`SQLITE_TMPDIR`）；SQLite 3.54.1）：
  - GNU production FILE：wall 3.12 s，caller pragma 2→2，maps peak 50，SQLite
    highwater 10,254,256 B (~9.78 MiB)，VmHWM 14,996 KB，live temp peak 2 files /
    61,088,300 B，leftover 0，postings 333,333 / 666,667，digest `7bc1592e…`。
  - GNU MEMORY 参考（同 seed/DB 数据）：wall 3.43 s，maps peak 50（virtual
    212,680,704 B vs FILE 147,623,936 B），highwater 75,485,352 B (~71.99 MiB)，
    VmHWM 94,972 KB，live temp peak 0，postings/digest 与 production 完全相同
    `7bc1592e…`。
  - musl static production FILE：wall 4.00 s，caller pragma 2→2，maps peak 34
    （virtual 17,657,856 B），highwater 10,254,256 B，VmHWM 14,156 KB，live temp
    peak 2 files / 61,088,300 B，leftover 0，postings/digest 相同 `7bc1592e…`。
  - musl static MEMORY 参考：wall 4.27 s，maps peak 1,180，highwater 75,485,352 B，
    VmHWM 96,688 KB，live temp peak 0，postings/digest 相同 `7bc1592e…`。
  - typed blocker：本票明确禁止修改主机全局 sysctl，故未在当前环境重新把
    `vm.max_map_count` 改为 150 重跑“原 MEMORY failure vs 新 FILE success”真实生产
    对照；该结论引用 #142 已验收的隔离 VMA=150 证据（MEMORY `stmt2` NOMEM vs FILE
    success + GNU 对照），本轮以 default-limit 生产 FILE vs MEMORY-reference 及
    隔离临时目录/真实 temp 文件 61 MB 量级/资源对比补充。未重跑 16M 或真实 #140 库。
- 复现命令：
  ```bash
  cargo test -p xref-index --test posting_rebuild_production
  cargo test -p xref-index --lib posting_rebuild
  cargo test -p xref-index --lib posting_rebuild_failpoint
  # 500k production scale (fresh scratch dir; no overwrite; ignored by default)
  XREF_145_SCALE_DIR=/path/to/fresh-scratch XREF_145_MODE=production \
    cargo test --release -p xref-index --test posting_rebuild_production_scale \
      -- --ignored --nocapture
  ```
