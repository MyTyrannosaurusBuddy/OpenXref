# 性能记录

本文件只记录测量,不设门槛。所有数字都是本机、本语料的结果,不外推 AOSP。

> 口径说明（2026-12）：Linux kernel 相关测量已按用户决定标记为「历史记录」，
> 不再作为当前规模或性能结论；resolver-bucket 分支不再投入。当前实际部署目标
> 仅为 `deploy/cloud` 的 XNU 索引。

固定公开 XNU revision 的中型读取基线（提交 `0063c43`，语料 `f6217f8`，5,698 tracked
文件）见 [xnu-reading-baseline.md](xnu-reading-baseline.md) 与 `docs/data/xnu-reading.*`；
它是单客户端 L1 顺序读取基线，不是并发负载或 SLO，也不外推 AOSP/OpenGrok。

## 语料与环境

- 语料:Redis `b5e642e03d7bc1206ebecdf1d911e8108cf58e3a`(`git clone --depth 1`)
- 机器:Intel Core Ultra 7 255H(16 核),32 GB,Windows
- 构建:`cargo build --release -p xref-cli`
- 方法:`XREF_TIMING=1`,每次使用**独立冷输出目录**(`-o` 新目录,无 facts 缓存),
  记录 `discover / capture / parse / store / resolve / trigram / publish` 与
  `elapsed`。

## 全量索引(基线 vs 优化后)

基线三次:`193.15s / 192.26s / 190.99s`
优化后:`13.991s`(elapsed;wall 14.409s)。下表“优化后”一列来自 review 的独立复跑,不与开发机单次混用。

| 阶段 | 基线(代表值) | 优化后 |
|---|---|---|
| discover | 0.19s | 0.159s |
| capture | 1.23s | 0.812s |
| parse | 1.16s | 1.104s |
| store | 5.69s | 5.994s |
| **resolve** | **184.7s** | **5.569s** |
| trigram | 0.31s | 0.335s |
| publish | 0.02s | 0.018s |

resolve 内细分(优化后,review 复跑):`merge.count 3334`、
`merge.loc 0.019s`、`merge.exec 0.138s`、`merge 0.349s`。

### 根因与修复

`DELETE FROM symbols` 单项在基线占 179.4s(只有 3334 个 symbol)。
`refs.enclosing_symbol_id` 有外键但**没有索引**,且为 `NO ACTION`,
每删除一个 symbol 都要全表扫描 53.9 万条 refs。
修复:该列加索引,外键改为 `ON DELETE SET NULL`(`INDEX_FORMAT` 见 design.md,
`INDEX_FORMAT=11`)。

## 对拍方法

同一变更序列下比较基线与优化后的索引:

- `symbols`、`symbol_locations`、`refs`、`ref_targets`、`includes`:双向 `EXCEPT`,差异 0;
- `files`:排除 generation 与时间戳字段后差异 0;
- `content.bin` 与 `seg-0.xtg`:SHA-256 完全一致。

另:188 条 Rust 测试(含增量 vs 全量对拍的 search/xref/规范化 DB 比较)全部通过,
`fmt`、`clippy` 干净。

## 批量 refs 优化(第二批)

与上一节是**不同运行**,数字不混用。review 冷跑:

`store.file 0.0437s / symbols 2.138s / refs 2.145s / includes 0.0192s /
commit 0.642s / sum 4.989s / store 5.014s / elapsed 12.612s / wall 12.901s`

对拍:上一版与本版的 `symbols / symbol_locations / refs / ref_targets / includes`
双向 `EXCEPT` 全 0;`files` 排除代际与时间戳后 0;`content.bin` 与 `seg-0.xtg`
哈希一致。WAL/synchronous 未改变。

## symbols 冗余 UPDATE 清理(第三批)

- **dev 观察**:symbols 2.14s → 2.01s(upsert 1.61s + location 0.39s;`is_local` 并入 upsert)。
- **review 独立复跑**:symbols = 2.109s(upsert 1.638s、location 0.471s、is_local = 0)、
  store = 4.988s、elapsed = 12.665s;上一版为 symbols 2.138s、store 5.014s、elapsed 12.612s。
- **结论**:差异属噪声级,**整体性能提升未证实**。该提交按“语义等价清理”
  (消除每符号一次冗余 UPDATE)接受,不作为已证明的优化收益。
- `RETURNING id` 变体实测更慢,**未采用**。
- 后续 symbols 若继续,应做**有界批量 + id 映射**的算法级方案,而不是继续微调单条语句。

## symbols 批量 + 删除 refs(name) 索引(第四批)

数字只来自 review 冷跑,不混用开发机单次值。

- **a55b5d6(批量 symbols/locations + id 映射)与 2b0398e(删除未使用的
  `refs(name)` 索引)** 由 review 在同一次冷跑中确认:
  `elapsed 10.460s`(`wall 10.769s`)、`store 2.897s`、`symbols 1.079s`、
  `refs 1.177s`、`commit 0.552s`。
- dev 观察(仅记录,不作验收):symbols 2.14s → 1.18s;去掉未使用索引后 store → 2.83s。
- 对拍:与上一版 `symbols/locations/refs/targets/includes` 双向 `EXCEPT` 全 0,
  `files` 排除代际/时间后 0,`content`/`trigram` 哈希一致。
- 依据:生产代码中没有任何 `refs.name` 查询。

## 8 KiB SQLite 页(第五批)

review 冷跑(**0ced096**):`elapsed 10.050s`(`wall 10.373s`)、`store 2.516s`
(`symbols 1.004`、`refs 1.067`、`commit 0.366`);SQLite 体积
`127,320,064B`,上一版 `128,143,360B`,减少 `823,296B`。
所有语义表与 `content`/`trigram` 对拍无差异。

## 增量索引

`tools/bench-incremental.ps1`(1000 文件语料,只记录):

| 场景 | wall | discover | capture | parse | store | resolve | trigram | publish |
|---|---|---|---|---|---|---|---|---|
| 首建 | 1.17s | 24ms | 352ms | 515ms | 59ms | 9ms | 2ms | 13ms |
| 修改 100 个 | 0.51s | 24ms | 197ms | 87ms | 59ms | 10ms | <1ms | 13ms |

索引体积(同上):首建 `gen 1.10MB / packs 43,780B(1) / facts 857KB /
docids 78KB / total 2.04MB`;修改 100 个后 `gen 919KB / packs 48,360B(2) /
facts 943KB / docids 78KB / total 3.07MB`(旧代不回收,GC 属 M6)。


## trigram posting 压缩（delta+varint）

**开发测量**（Redis，本机，单次）：
- segment 体积 10.9MB → 3.9MB；
- 索引耗时 9.78s → 9.86s；
- 查询 P50：`zmalloc` 4.1ms → 4.9ms，`int` 1.9ms → 2.7ms，正则 25.2ms → 26.3ms；
- 冷启动 open+query（CLI，含进程启动，端到端代理）189ms → 141ms。

**Review 复跑**（独立验证，验收依据）：
- 压缩索引 `trigram=3.9MB`，build `elapsed=10.284s`（wall 10.552s）；
- 查询交替 7 次中位数：`zmalloc` 5.593 → 6.524ms（+0.931ms），`int` 2.684 → 2.708ms（基本持平），正则 21.280 → 21.172ms（基本持平）；
- 冷启动分解未独立测，开发代理值不作为 review 结论。

**口径**：开发机数字为单次测量，仅作记录；以上 review 数字为验收依据。

**对拍**：分页全量逐字段比较（hits、next_offset、complete、truncated、candidate_files、scanned_files、full_scan、degraded，页数一致，后续请求显式携带 snapshot_id，查询 URL 编码）。Redis `zmalloc` 9 页/806 hits、`replicaof` 4 页/302、`diskless` 4 页/324，两套索引完全一致。


## 流式 parse/store(有界工作集)

同口径外部 `PeakWorkingSet64`(kernel 子集 drivers/net):
- f5399da(旧):**5,086.3 MB**,elapsed 145.807s
- 66e81a0(流式):**3,260.8 MB**,elapsed 142.362s
- **真实峰值降低 35.9%**(不是 10×);吞吐基本持平。
- 阶段末 Current RSS(另一口径,非峰值):约 2.16GB → 227MB,不能当作峰值。
- kernel 子集 files/symbols/refs 计数一致;`content.bin` 与 `seg-0.xtg` SHA-256 一致;Redis 前后 DB/content/trigram 对拍无差异。

块大小扫描(同一子集,外部峰值):
| parse_chunk | elapsed | peak |
|---|---|---|
| 64 | 149.9s | 3,261.0 MB |
| 128 | 145.2s | 3,256.1 MB |
| 256 | 144.1s | 3,260.1 MB |

峰值几乎不随块大小变化,说明剩余峰值不来自保留的解析块(更可能来自单文件瞬时分配、分配器未归还或 mmap)。最大单文件 items = 33,493。默认 256;64/128/256 为子集结果,吞吐差异含噪声。items 预算为下一批设计。

## resolver 分桶原型前置测量(开发测量)

临时 `(name,id)` 索引成本(kernel 子集索引库副本,1.59GB):
- 创建:3.62s,索引体积 125,788,160B
- 删除:0.08s
- 删除后 `freelist_count=15,355` 页(约 120MB 未归还);`wal_checkpoint(TRUNCATE)` 后文件仍为 1,718,509,568B

结论:临时索引不是零成本(创建耗时 + 120MB 残留);是否持久化要同时看查询收益与 store 回退。

## resolver 分桶查询成本 spike(kernel 子集,开发测量)

- 未解析引用的 distinct name:117,536
- 10k name 批:refs 70,873 行,查询 0.26s;symbols 32 行,0.01s
- 20k name 批:refs 183,492 行,查询 0.83s;symbols 319 行,0.02s
- (name,id) 索引:创建 3.62s、125.8MB

结论:按名查询的成本远低于当前 resolve(该子集约 87s),分桶在查询侧可行;最终是否值得仍以完整对拍、峰值与总耗时为准。

## merge 记录流式化实验(kernel 子集,开发测量)

- 基线(7d69a24):140.2s,峰值 1,987.0MB;merge 5.14s(setup 3.10s、plan 1.14s)
- 流式 symbol_file_roles + Vec 文件去重:185.1s,峰值 1,986.8MB;merge 6.20s(setup 3.61s、plan 1.48s)
- 峰值无变化(噪声内),merge 阶段反而慢约 1s;总耗时差异主要来自 store/stream 阶段的运行间波动。
- 结论:不合入。峰值不由 merge 记录主导,该改动没有可测收益。

## XNU 索引线程扩展与 system CPU（2026-12-11，issue #16）

同一 XNU revision、同一台 256 核/503GB 计算云、同一默认 `parse_chunk`/`ref_batch`，
每档独立完整索引一次；运行前 load average 约 19，`perf stat` 因
`kernel.perf_event_paranoid` 权限不可用，CPU migrations 未能采集；下表 page faults
和 context switches 来自 `/usr/bin/time -v`。

| threads | wall | user | sys | CPU% | peak RSS | voluntary ctx | minor faults |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 4 | **110.62s** | 128.31s | 61.84s | 171% | 670,536 KB | 3,310,029 | 5,553,017 |
| 8 | 124.67s | 156.77s | 258.26s | 332% | 670,892 KB | 4,546,648 | 5,541,858 |
| 16 | 145.82s | 156.22s | 901.35s | 725% | 671,028 KB | 1,506,362 | 5,101,596 |
| 32 | 147.05s | 157.48s | 1,766.05s | 1308% | 671,588 KB | 1,600,003 | 5,256,158 |
| 64 | 133.40s | 177.19s | 2,273.44s | 1837% | 673,048 KB | 3,476,660 | 4,785,865 |
| 128 | 180.57s | 226.28s | 4,837.60s | 2804% | 674,400 KB | 3,411,965 | 4,668,232 |

六次运行的 files/symbols/refs 完全一致：5,683 / 434,529 / 2,150,402。
结论：

- 在这份 xnu 语料上，4 线程最快；128 线程约慢 63%，system CPU 却增长约 78 倍。
- 线程越多，并行解析的红利很快被内核态/调度/上下文切换成本吃掉；不能把
  “128 线程”当成默认性能优势。
- xnu 部署脚本的默认线程数改为 **4**；更大语料仍可用 `RAYON_NUM_THREADS` 覆盖。
- Trigram（1.6s）不是瓶颈，冻结其架构，不因该 issue 重构。
- 单次测量、共享服务器 load 约 19；没有重复多轮，故不宣称精确比例，只确认方向。

## 文件内可点击符号 spans（2026-12-11，xnu 云端）

> 历史记录：这组数字未保存当时的 snapshot/窗口/build 标识，不能与当前实现
> 直接比较；保留仅用于说明当时的交互和数量级。

- `GET /api/v1/xref/spans`，窗口 `kern_shutdown.c:0..600`：625 spans，
  响应 153,383 bytes。
- 服务端 loopback：8.4–9.8ms/次；经 openresty + Tomcat：178–181ms/次
  （含 TLS/反代/网络）。
- 对照的点查询 `/api/v1/xref` loopback：1.5–2.0ms/次。
- 浏览器实测：`systemcalls.c` 渲染 129 个可点击 spans、2 个非链接
  unresolved；点击 resolved reference `throttle_lowpri_io` 跳到
  `spec_vnops.c:1963`，右侧加载 10 条 references；点击空白/unresolved
  不新增 xref 请求。慢 A/快 B 的 spans、xref 竞态均已验证不会覆盖新视图。

## xnu 全量索引：计算云首次部署（2026-12-11）

语料与主机：

- 源码：`~/decompile/xnu`，commit `f6217f891ac0bb64f3d375211650a4c1ff8ca1ea`，244MB；
  `find` 统计 5,730 个文件；索引器记录 5,683 个文件（4,262 parsed、13 skipped）。
- 主机：10.227.192.155，256 核 / 503GB RAM / Ubuntu 20.04；运行前 load average 约 13。
- 参数：`RAYON_NUM_THREADS=128`，默认 `parse_chunk=256`、`ref_batch=100000`。
- 源码通过 `~/openxref/src/xnu -> ~/decompile/xnu` 软链接只读访问；
  所有输出在 `~/openxref/index/xnu`。

结果（首次全量，无父代）：

| 指标 | 数值 |
|---|---|
| wall（`/usr/bin/time`） | **197.140s（3:17）** |
| user / sys | 237.90s / 5,720.24s |
| CPU（`/usr/bin/time`） | 3022% |
| 真实峰值 RSS | **674,272 KB（约 658 MiB）** |
| files | 5,683（4,262 parsed、13 skipped） |
| symbols | 434,529 |
| refs | 2,150,402（1,442,725 resolved、239,184 ambiguous、177,559 unresolved） |
| includes | 33,006 |
| trigram | 11.2 MB |
| facts | 24 hits / 4,238 misses（首建） |
| 输出体积 | 1.3GB |
| generation | `gen-1796970896924` |

阶段耗时（同一次运行）：capture 0.8s；parse 121.5s；store 24.6s
（symbols 10.9s、refs 10.5s、commit 2.9s）；merge 2.0s；resolve 47.5s
（refs 35.3s、apply 10.5s）；trigram 1.6s；publish 0.13s。
`stream 147.1s` 是 parse 与 store 的合计。

说明：

- 这是单机、单语料的一次测量，不外推 AOSP；xnu 只有 5,683 个索引文件。
- 3022% CPU 说明解析阶段确实并行；SQLite 写入和 resolver 仍串行。
  `sys` 时间远大于 wall 是并行线程系统调用累计值，不是墙钟。
- 索引发布后 `CURRENT` 存在；`git -C ~/decompile/xnu status --porcelain`
  为空，索引期间未修改源码。
- 外网端到端验证（同一域名、经 openresty + Tomcat 代理）：
  `panic` 搜索返回 200 hits，客户端耗时约 262ms；stats、tree、file、
  xref 请求均为 200。真实 Chrome 中搜索、打开
  `bsd/dev/arm/systemcalls.c`、显示 xref 候选均正常。

## 混合 add/delete/rename 语义等价（2026-12-18，issue #32）

小规模可复现语义基准见 `docs/incremental-mutations.md`（脚本
`tools/bench-incremental-semantics.py`，golden
`docs/data/incremental-mutations.golden.json`，归档结果
`docs/data/incremental-mutations-d00944c.{manifest,results}.json`）。
固定 seed `20261218` 的 15 文件 fixture 执行 2 新增 / 2 删除 / 2 重命名后，
增量构建（facts 13 hit / 2 miss，wall 0.2041s，峰值 RSS 17,240 KB）与空目录
clean rebuild（0 hit / 15 miss，wall 0.2258s，峰值 RSS 16,560 KB）在同一最终
源树上 normalized manifest 与逻辑 SQLite digest 完全一致；旧 pinned generation
只读检查后 manifest/payload digest 与 CURRENT 不变；10 条搜索与 9 条点引用
golden 全通过。这只是一次小规模语义对拍记录，不设门槛，也不替代 XNU/10k/100k
规模结果或 warm-server SLO。
