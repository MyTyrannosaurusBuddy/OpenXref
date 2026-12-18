# 混合 add/delete/rename 阶段语义等价基准（#32）

这份基准补齐 #32 的增删/重命名混合阶段：用固定种子生成一个小语料，先建索引并
保留旧 generation，再对**同一最终源树**分别执行增量索引和空目录 clean rebuild，
独立 golden 校验文件集合、旧路径、搜索与点引用结果、旧 pinned generation 可读性，
并记录 wall、峰值 RSS、磁盘占用、facts 复用与 extractor 42→43 的差分记录。

它是小规模可复现语义基准，**不是** AOSP/XNU/10k/100k 规模重跑，也不是检索质量
准确率或 warm-server SLO 证明。脚本复用 `tools/bench-scale.py` 的环境发现、
子进程测量、manifest/index 字段、目录字节和规范化 SQLite logical digest helper，
不改索引格式、refs 语义或服务实现。

## 文件与命令

- Harness：`tools/bench-incremental-semantics.py`
- 独立 golden：`docs/data/incremental-mutations.golden.json`
  （sha256 `3d8a2e6f09e8a424080792d91fcffc5fb89b054bbe0ae504dfa73405945480ab`）
- 测试：`tools/test_bench_incremental_semantics.py`（6 项；`XREF_BIN` 存在时运行
  真实 binary smoke）
- 归档实跑结果：
  `docs/data/incremental-mutations-d00944c.manifest.json` 与
  `docs/data/incremental-mutations-d00944c.results.json`

```bash
python3 tools/bench-incremental-semantics.py \
  --out ~/openxref-bench/incremental-mutations-d00944c \
  --binary /path/to/xref --seed 20261218 --threads 4 --force

XREF_BIN=/path/to/xref python3 tools/test_bench_incremental_semantics.py -v
```

默认成功后只保留 `manifest.json`、`results.json` 和 `serve-old.log`；`--keep` 额外
保留语料和两个索引目录；`--smoke` 与默认一样在成功后清理语料和索引（用于 CI/临时
运行）。CI package job 使用构建出的 release binary 运行同一测试命令。

## 固定 fixture 与 golden

- generator version **1**，固定 seed **20261218**，`base_mod_files=10`。
- 初始 15 个文件：10 个 `src/mod_NN.c`、`src/keep.c`、`src/delete_{a,b}.c`、
  `src/rename_before_{a,b}.c`。
- 固定混合变更：新增 `src/added_{a,b}.c`（2），删除 `src/delete_{a,b}.c`（2），
  重命名 `src/rename_before_{a,b}.c` → `src/rename_after_{a,b}.c`（2，内容不变）。
  最终仍为 15 个文件；旧路径 4 个（删除 2 + 旧重命名 2）。
- 初始/最终语料摘要：
  - before：2,147 B，`95443dc36182623fbfa3ae121f7ff2724149219b0e9c427562b32ae14132d8e4`
  - after：2,135 B，`d90e9b14392c54eb7688f917b86ffd3a5bd88bc2b56633061f90cea037977be3`

Golden 是独立文件而不是脚本内自证常量，包含：

- `expected_versions`：`index_format=22`、`extractor_version=43`（两者变化时必须
  显式更新 golden）；
- `expected_files`：初始/最终文件清单、deleted/added/renamed/removed/old_paths；
- 10 条搜索预期（old/new 各 5 组）：删除符号在旧代命中 2 / 新代为 0；重命名符号
  旧代指向 `rename_before_a.c`、新代指向 `rename_after_a.c`；新增符号旧代为 0 /
  新代命中 2；保留符号两代一致；
- 9 条点引用预期（old/new）：保留、删除旧代、重命名旧代/新代、新增新代的
  `status=resolved` 与 definition 路径/行号；以及新代对已删除/旧重命名路径返回
  `file not found`（CLI 非零退出、无 JSON）、旧代对新增路径返回 HTTP 404
  `not_found`；
- `old_generation`：`readable_files`（旧代仍能读出被删/旧重命名文件内容）、
  `absent_files`（旧代对新路径 404）；
- `extractor_bump`：extractor 42→43 的 per-kind/per-status 差分与原因（见下节）。

Harness 在运行前校验 golden 形状、版本、种子和 extractor bump 差分算术
（old/new/delta、kind/status 矩阵汇总、verification generation 计数），失败时输出
可读 `results.json` 而非只留 traceback。

## 固定实跑身份与测量口径

- Binary：commit `d00944cf68c3b0f105be2aae8050d99e1ec0c9d2`，`dirty=false`，
  version `0.1.0`，index format `22`；binary sha256
  `d84ffab055f8067ee6928f3892e18d3f0024b55524db028404479651b07079b6`。
  （`084ed2f` 是之后 #45 的只读 Git plumbing allowlist，不改 index/search。）
- 主机/环境：Linux WSL2 `6.18.58.1-microsoft-standard-WSL2` x86_64，Intel Core
  Ultra 7 255H，16 vCPU，RAM 8,132,468 KB，Python 3.12.3，`RAYON_NUM_THREADS=4`。
- wall：Python `time.perf_counter` 包住每个独立子进程；峰值 RSS：`/usr/bin/time
  -v` 的 `Maximum resident set size (kbytes)`。
- 缓存口径：初始构建在 `index-incremental` 建 15 个文件并写 facts；混合变更后
  同一目录增量构建复用 facts（13 hit / 2 miss：2 个新文件 miss，其余内容命中）；
  clean rebuild 使用空 `index-clean` 目录（0 hit / 15 miss）；旧 generation 保留在
  `index-incremental/generations/` 中。

## 实跑结果

| 阶段 | wall | 峰值 RSS | facts | 当前 generation bytes | index dir bytes |
|---|---:|---:|---|---:|---:|
| 初始 full | 0.2383 s | 16,788 KB | 0 hit / 15 miss | 271,282 | 310,248 |
| 混合变更增量 | 0.2041 s | 17,240 KB | 13 hit / 2 miss | 266,721 | 611,603 |
| 同最终树 clean rebuild | 0.2258 s | 16,560 KB | 0 hit / 15 miss | 271,282 | 310,220 |

增量 generation 较小是因为它保留 delta 视图/旧代依赖；index dir 包含保留的旧
generation 与 facts，故目录字节更大。小语料下启动开销主导 wall，不能从 0.02s
差值外推大语料性能。

语义对拍全部通过：

- normalized manifest 一致：format 22、extractor 43、files 15、symbols 30、refs 15；
- 规范化逻辑 SQLite digest 一致（`files`、`symbols`、`symbol_locations`、`refs`、
  `ref_targets`），combined sha256
  `df70d5b467b8536450f89aaca72625c2d0708da8ff9621a5d18f69e570ef7ff4`；
  rows：files 15 / symbols 30 / symbol_locations 30 / refs 15 / ref_targets 15；
- 10 条搜索 golden 在 old/new 均满足，增量与 clean 的规范化 JSON（去掉
  `snapshot_id`/`generation`，保留 hits/count/evidence）逐条一致，0 mismatch；
- 9 条点引用 golden 全部满足，增量与 clean payload 逐条一致，0 mismatch；
- `old_generation`（`gen-1797577692555`）manifest sha256 前后均为
  `830112f2057d1f63c42ddbd289d04bbe50277ca2beca48d651e0430ff437c698`；
  payload sha256 前后均为
  `1a0d15277ed2d56c48fd5464fdb84d8ebe1347ddc9b04cbd07bcd6526ca11c8e`；
  `CURRENT` 在增量后为 `gen-1797577692787`，保留快照 HTTP 只读检查后未变化；
  旧代可读出 4 个旧文件内容，对 4 个新路径均返回 404 `not_found`；
- 旧 pinned 代通过临时 loopback `xref serve --index index-incremental --snapshot
  <old>` 只读验证；payload digest 逐字节覆盖 manifest/index.sqlite/content/segments，
  只忽略打开旧代时可能生成的 `index.sqlite-wal`/`index.sqlite-shm` 临时 sidecar
  （与 #46 同口径），主库和其他文件都参与比对。

## Extractor 42→43 差分记录

Golden 的 `extractor_bump` 固化了从已有只读 XNU generation 统计得到的
per-kind/per-status 差分和一句原因（没有新建 XNU generation）：

- old：extractor 42 / format 21，`gen-1797416773982`，files 5,683，symbols 405,202，
  refs 2,201,798；new：extractor 43 / format 22，`gen-1797571864229`，files 5,683，
  symbols 399,018，refs 2,215,111；同源 commit
  `f6217f891ac0bb64f3d375211650a4c1ff8ca1ea`。
- 对照 generation `gen-1797496227437`（extractor 43 / format 21）的 symbols/refs
  计数与 new 完全相同，因此差分归因于 extractor 42→43，而非 index format 21→22。
- 原因（commit `46b13056d8d9065776ff19dabe71af40801befb6`）：extractor 43 不再把
  未命名 C/C++ 参数的类型标识符（如 `void f(thread_t)`、`thread_t *`）发布成
  variable 定义；去掉这些伪 variable 后，类型出现不再被当作 definition 位置而
  从 refs 中抑制，也不再遮蔽真实的类型别名，因此 symbol/ref 分布发生变化。
- per-kind symbols 只变 `variable`：230,775 → 224,591（**-6,184**），其他 kind
  均为 0；
- per-status refs：resolved +3,765、ambiguous +2,883、unresolved +6,656、
  unsupported +9（总计 +13,313）；per-kind/status 明细见 golden
  （例如 type ambiguous +11,786、reference ambiguous -8,712、reference resolved
  +6,327）。
- 参考计数是分布证据，不是准确率 oracle；更早的 434,529 → 405,202 因当时未记录
  builder/extractor 仍不归因，见 `docs/extractor-symbol-delta.md`。

## Index format / extractor version 变化时如何更新 golden

Golden 绑定版本是刻意约束，**不允许只手改数字绕过**。触发条件：`INDEX_FORMAT`
或 `EXTRACTOR_VERSION` 变化，或 fixture 语义/预期输出变化。由执行该
format/extractor bump 的提交作者负责更新，并在提交说明中列出：

1. 用新 binary（clean commit，记录 commit/sha256/index format/extractor）重新跑
   `python3 tools/bench-incremental-semantics.py --out <new-out> --seed 20261218 --threads 4 --force`，
   确认退出 0 且 `results.json` 为 `status=success`；如作为新归档证据，重新生成
   `docs/data/incremental-mutations-<short-sha>.{manifest,results}.json`，不要复用旧
   binary 的结果。
2. 显式更新 `docs/data/incremental-mutations.golden.json`：
   - `expected_versions.index_format` / `expected_versions.extractor_version` 改为新值；
   - 若增删/重命名的预期文件、搜索命中、点引用或旧代行为变化，同步更新对应字段；
   - 若 extractor bump：更新 `extractor_bump` 的 `from`/`to`、验证 generation、按
     kind/status 的实际计数差分与一句可核对原因（从同源只读 generation 统计，
     不编造数字；无法归因的历史下降继续明确不归因）。
3. 同步更新测试中固定的版本断言：`tools/test_bench_incremental_semantics.py` 里的
   `expected_versions`（当前 pin 为 `{"index_format": 22, "extractor_version": 43}`），
   以及任何受影响的文档计数；这是 second gate，避免只改 golden 绕过。
4. 校验命令：`XREF_BIN=/path/to/xref python3 tools/test_bench_incremental_semantics.py -v`
   （6/6，含真实 binary smoke）、`XREF_BIN=... python3 tools/test_bench_scale.py -v`
   （9/9）、`cargo test --workspace --quiet`；harness 运行前校验 golden shape 与
   `extractor_bump` 差分算术，版本不匹配会失败；CI package job 运行同一 smoke；
   最终由只读复核检查 golden diff、归档 manifest 中 binary commit/sha 与测试结果。
5. 回滚/失败：若更新后 harness 失败，保留失败 `results.json` 与日志，先修 fixture/
   预期或回退版本再重跑，不用手改 `results.json` 或跳过 golden 校验。

## 限制（未测/未覆盖）

- 仅小规模合成 C 语料与固定 6 个变更操作；不代表 AOSP/XNU 或真实仓库分布。
- 未重跑 Linux/XNU/10k–100k 规模归档；本片只提供小规模语义等价阶段和 golden。
- 查询耗时包含 CLI 进程启动和 snapshot open，不是 warm-server SLO。
- 旧 pinned 代可读性使用临时 loopback `xref serve --snapshot` 验证；不是线上
  服务或并发读取测试。
- Golden 绑定 index format 22 / extractor 43；任一版本变化时必须显式更新 golden
  及其 extractor_bump 记录，不能静默漂移。
- 本片不改索引/refs/服务实现，只新增 benchmark 脚本、fixture/golden、归档结果、
  测试与说明；`docs/roadmap-progress.md` 中 #32 的早期 434,529 未归因项仍保留。
