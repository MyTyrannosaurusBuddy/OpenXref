# 性能记录

本文件只记录测量,不设门槛。所有数字都是本机、本语料的结果,不外推 AOSP。

## 语料与环境

- 语料:Redis `b5e642e03d7bc1206ebecdf1d911e8108cf58e3a`(`git clone --depth 1`)
- 机器:Intel Core Ultra 7 255H(16 核),32 GB,Windows
- 构建:`cargo build --release -p xref-cli`
- 方法:`XREF_TIMING=1`,每次使用**独立冷输出目录**(`-o` 新目录,无 facts 缓存),
  记录 `discover / capture / parse / store / resolve / trigram / publish` 与
  `elapsed`。

## 全量索引(基线 vs 优化后)

基线三次:`193.15s / 192.26s / 190.99s`
优化后:`13.99s`(wall 14.41s)

| 阶段 | 基线(代表值) | 优化后 |
|---|---|---|
| discover | 0.19s | 0.17s |
| capture | 1.23s | 0.88s |
| parse | 1.16s | 1.08s |
| store | 5.69s | 5.82s |
| **resolve** | **184.7s** | **5.57s** |
| trigram | 0.31s | 0.31s |
| publish | 0.02s | 0.02s |

resolve 内细分(优化后):`merge.setup 0.16s`、`merge.plan 0.05s`、
`merge.count 3334`、`merge.loc 0.03s`、`merge.targets <1ms`、
`merge.symbols 0.03s`、`merge.exec 0.12s`、`merge 0.35s`。

### 根因与修复

`DELETE FROM symbols` 单项在基线占 179.4s(只有 3334 个 symbol)。
`refs.enclosing_symbol_id` 有外键但**没有索引**,且为 `NO ACTION`,
每删除一个 symbol 都要全表扫描 53.9 万条 refs。
修复:该列加索引,外键改为 `ON DELETE SET NULL`(`INDEX_BATCH` 见 design.md,
`INDEX_FORMAT=11`)。

## 对拍方法

同一变更序列下比较基线与优化后的索引:

- `symbols`、`symbol_locations`、`refs`、`ref_targets`、`includes`:双向 `EXCEPT`,差异 0;
- `files`:排除 generation 与时间戳字段后差异 0;
- `content.bin` 与 `seg-0.xtg`:SHA-256 完全一致。

另:187 条 Rust 测试(含增量 vs 全量对拍的 search/xref/规范化 DB 比较)全部通过,
`fmt`、`clippy` 干净。

## 增量索引

`tools/bench-incremental.ps1`(1000 文件语料,只记录):

| 场景 | wall | discover | capture | parse | store | resolve | trigram | publish |
|---|---|---|---|---|---|---|---|---|
| 首建 | 1.17s | 24ms | 352ms | 515ms | 59ms | 9ms | 2ms | 13ms |
| 修改 100 个 | 0.51s | 24ms | 197ms | 87ms | 59ms | 10ms | <1ms | 13ms |

索引体积(同上):首建 `gen 1.10MB / packs 43,780B(1) / facts 857KB /
docids 78KB / total 2.04MB`;修改 100 个后 `gen 919KB / packs 48,360B(2) /
facts 943KB / docids 78KB / total 3.07MB`(旧代不回收,GC 属 M6)。
