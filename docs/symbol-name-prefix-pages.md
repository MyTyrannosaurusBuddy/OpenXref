# 固定快照符号名前缀可恢复有界续页（库层，#318）

本票在 `xref-index` 库层为已加载的固定快照 `Searcher` 增加 **opt-in 的符号名前缀
可恢复有界分页入口**：

```rust
Searcher::symbol_name_prefix_page(
    &self,
    snapshot_id: &str,
    prefix: &str,
    request: SymbolPrefixPageRequest,
) -> Result<SymbolPrefixPage, SymbolPrefixPageError>
```

它与既有 #102 `Searcher::symbol_name_prefix_top_k`、旧 `/symbols`
offset/substring/qualified 查询行为完全分离，不修改它们。仅修改
`xref-index` 库层、库测试与本文档：不新增或修改 HTTP/CLI/MCP/Web/context，
不改 retained/default serving，不改索引格式、schema 或已有
`idx_symbols_name` 索引，不宣称 Android17 全树性能。无 server session / global
cache，不物化、不保留已访问页/行，每次续页只读取本次页所需的至多
`limit + 1` 个候选身份（以及一次 cursor key 主键校验读取）。

## API 与类型

新类型同时从 `xref_index::search` 与 crate 根部导出：

- `SymbolPrefixPageRequest { limit: usize, cursor: Option<String> }`
  - `Default`：`limit = DEFAULT_SYMBOL_PREFIX_LIMIT`（20，复用 #102 常量）、
    `cursor = None`；`first_page(limit)` / `with_cursor(limit, token)` 构造便捷；
  - `limit` 必须为 `1..=MAX_SYMBOL_PREFIX_LIMIT`（1..=100，复用 #102 常量与
    `validate_symbol_prefix_limit`）；非法值返回 typed `InvalidLimit`，绝不
    clamp。
- `SymbolPrefixPageOutcome { Exhausted, Truncated }`
  - `Exhausted`：有序遍历到达所请求 prefix 范围末尾，`next_cursor = None`。
    **仅当本页输入 `cursor = None`（完整首屏）且 `entries` 为空时**，才是该
    固定快照/字面前缀的 proven no-match。由 continuation token 恢复的空
    `Exhausted` 尾页只说明该 key 之后没有剩余匹配，不代表全局 no-match（前页
    可能已返回身份）。
  - `Truncated`：已返回 `limit` 条，并用第 `limit + 1` 个 lookahead 身份证明
    仍有后续；`next_cursor = Some(...)`。
  - 没有 `total` / `total_exact` 等总数或精确计数声明；调用方不得在无总数时
    宣称 exact。`next_cursor.is_some()` 当且仅当 `outcome == Truncated`。
- `SymbolPrefixPage { snapshot_id, prefix, limit, entries, outcome, next_cursor, work }`
  - `entries: Vec<SymbolPrefixEntry>`：复用 #102 的 identity 类型，字段为
    `symbol_id`、`name`、`scheme`、`kind`、`lang`、`container`（SQL NULL ->
    `container = None`）。不 join/过滤 location，不丢弃无 location 的
    orphan/external 身份；同名不同 `symbol_id` 永不合并；已有 symbol ID 语义
    完整保留。排序严格为
    `(name UTF-8 bytes ASC, symbol_id ASC)`，同页与跨页 key 均严格递增。
- `SymbolPrefixPageWork`：逐段真实 SQLite 工作量（非时间），见下文。
- `SymbolPrefixPageError`：`SnapshotMismatch { requested, loaded }`、
  `InvalidLimit { limit, max }`、`InvalidPrefix { message }`、
  `InvalidCursor { reason }`、`UnsupportedCursorVersion { version }`、
  `CursorSnapshotMismatch { requested, loaded }`、`CursorPrefixMismatch`、
  `InvalidCursorKey { reason }`、`CursorTooLarge { length, max }`、`Storage { message }`。
  所有失败 fail-closed，绝不降级为空 `Exhausted` 或悄悄重启/重 pin。

新常量：`SYMBOL_PREFIX_PAGE_CURSOR_VERSION = 1`、
`MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES = 4096`、
`SYMBOL_PREFIX_PAGE_ALGORITHM = "sqlite_symbols_name_keyset_two_segment_seek_v1"`。

校验优先级：显式 `snapshot_id` 精确等于 loaded snapshot（
`SnapshotMismatch`，在任何 limit/prefix/cursor 校验之前）→ `limit`
（`InvalidLimit`）→ `prefix`（`InvalidPrefix`）→ cursor 语法/完整性/版本 →
cursor pin 绑定 → cursor prefix 绑定 → key 解析/范围（`InvalidCursorKey`）。
输入 prefix 直接复用 #102 `validate_symbol_prefix` 与
`symbol_prefix_upper_bound`：非空、`<= MAX_SYMBOL_PREFIX_BYTES`（4096 UTF-8
bytes）、无 NUL；大小写敏感字面 UTF-8 字节 prefix，无 trim/折叠/Unicode
归一化，`%`/`_`/`*` 是普通字符（不使用 `LIKE`），全由 `char::MAX`（U+10FFFF）
组成的前缀复用 open-upper 分支（无有限上界返回 `None`）。

## 无状态 cursor 契约与绑定

`next_cursor` 是自包含 ASCII opaque token，格式版本前缀 `spp1`：

```text
spp1.<pin_hex>.<prefix_hash_hex>.<sort_code>.<last_id>.<last_name_hash_hex>.<checksum_hex>
```

- `pin_hex`：loaded snapshot id 字节的小写 hex；绑定精确 pin；
- `prefix_hash_hex`：字面 prefix UTF-8 字节的 BLAKE3 hex；绑定精确 prefix 字节
  （NFC/NFD 或不同大小写/cursor 均不能混用）；
- `sort_code`：固定 `nid1`，绑定排序 `(name UTF-8 bytes ASC, symbol_id ASC)`；
- `last_id`：上一页最后一个返回身份的稳定 `symbols.id`（canonical signed
  i64 decimal，拒绝前导零/`+`/`-0`/溢出）；
- `last_name_hash_hex`：该身份 `symbols.name` UTF-8 字节的 BLAKE3 hex；
- `checksum_hex`：前 6 个字段以 `.` 连接的 BLAKE3 hex，覆盖整个 payload；
  token 总长硬上限 4096 bytes（超限 `InvalidCursor`/`CursorTooLarge`）。

**key 绑定与有界 token 长度**：token 不内嵌可能任意长的 symbol name（prefix
最多 4096 bytes，而 DB 中 symbol name 可更长）；它绑定 `last_id` 与该 key 的
name 哈希。decode 只在**同一个不可变 pinned snapshot** 上用
`SELECT name FROM symbols WHERE id = ?1` 做一次 `INTEGER PRIMARY KEY`
主键查找，随后验证 name 哈希、`last_name.starts_with(prefix)`，并在有限上界
情形验证 `last_name < upper`。因此：

- token 长度不随 symbol name / prefix 长度增长（实测 >5000-byte symbol name
  的首屏仍产出有界 token）；
- 不存在/被改写/哈希不匹配/不在 prefix 范围内的 key 返回 typed
  `InvalidCursorKey`，不会触发段一泄漏 prefix 外身份或伪造 exhausted；
- 每个 continuation 页固定多一次主键校验读取（1 probe、1 row），单独计入
  `cursor_key_lookup_*`，不混入候选行 cap；无缓存、无跨请求/跨页状态。

合法 token 重放与改 page size 策略：

- 同 token + 同 limit 重放返回确定性相同页（entries/outcome/next_cursor/work
  均稳定）；重复请求旧 token 仍从该 key 之后开始，不自动跳到最新页；
- token 不绑定 `limit`：调用方可用同一 token 显式更换合法 page size（1..=100），
  续页仍从同一 `(last_name, last_id)` 之后开始，不自动跳过未消费页、不重 pin；
- 无服务端 session/global cache、无自动恢复；损坏/篡改 token 返回
  `InvalidCursor`，未知版本（如 `spp2...`）返回 `UnsupportedCursorVersion`，
  跨 pin 返回 `CursorSnapshotMismatch`，跨 prefix 返回 `CursorPrefixMismatch`，
  非法 key 返回 `InvalidCursorKey`，绝不悄悄重启首屏。

后续 HTTP/CLI/MCP/Web 若接入，可直接序列化/透传 `snapshot_id`、`prefix`、
`request.limit` 与 `request.cursor`/`page.next_cursor`；本票不新增这些适配层，
token 是不透明字符串边界，调用方不应解析或构造其内部字段。

## 两段有界 keyset seek 与 SQLite 查询计划

现有 schema 只有 `symbols.id INTEGER PRIMARY KEY`（rowid 别名）与
`idx_symbols_name ON symbols(name)`，因此索引隐式顺序为 `(name, rowid=id)`，
`ORDER BY name ASC, id ASC` 由索引自然顺序提供，不需要临时排序。索引与 schema
完全不变。

续页若写成 `(name > ? OR (name = ? AND id > ?))`，SQLite planner 不会利用隐式
`rowid` 尾列做组合 seek，而会退化成前缀范围过滤，VM 工作量随已访问同名/同前缀
长度线性增长。本实现因此使用两段各自独立的索引 seek：

1. **首屏**（`cursor = None`）：
   - 有限上界：`WHERE name >= ?1 AND name < ?2 ORDER BY name ASC, id ASC LIMIT ?3`
   - 全 U+10FFFF 无有限上界：`WHERE name >= ?1 ORDER BY name ASC, id ASC LIMIT ?2`
2. **续页**（`cursor = Some`）：
   - 段一（same-name）：`WHERE name = ?1 AND id > ?2 ORDER BY name ASC, id ASC LIMIT ?3`
     —— 计划直接 seek `(name=? AND rowid>?)`，深位点不扫描已访问同名身份；
   - 段二（next-name range，仅当段一未填满且未产生 lookahead 时执行）：
     有限上界 `WHERE name > ?1 AND name < ?2 ORDER BY name ASC, id ASC LIMIT ?3`，
     open-upper 为 `WHERE name > ?1 ORDER BY name ASC, id ASC LIMIT ?2`。
     由于 cursor key 已校验落在 `[prefix, upper)`，`(last_name, upper)` 内所有
     合法 UTF-8 字符串都属于该 prefix 范围。

**独立硬上限**：

- 段一 SQL `LIMIT` 固定为 `limit + 1`；Rust 迭代器在读取前再有总候选行
  `candidate_rows_accessed < limit + 1` guard；
- 段二 SQL `LIMIT` 只传**剩余量** `limit + 1 - candidate_rows_accessed`
  （执行时至少为 1），绝不传 `limit + 1`；同一总 guard 保证两段合计
  `candidate_rows_accessed <= limit + 1`；
- 仅当 `entries.len() == limit` 时再观察一行（lookahead）即设 `Truncated`，
  不 fetch/parse 第 `limit + 2` 行；无 `OFFSET`、`LIKE`、`COUNT(*)`、无界
  full scan、无临时排序 B-tree、不物化已访问行；
- `SymbolPrefixPageWork` 分开报告 `cursor_key_lookup_*`、`same_name_seek_probes`
  /`same_name_rows_accessed`/`same_name_sqlite_vm_steps`、`range_seek_probes`/
  `range_rows_accessed`/`range_sqlite_vm_steps`、`candidate_rows_accessed`、
  `entries_returned` 与总 `sqlite_vm_steps`（三段 VM 步数之和），所有数字为真实
  SQLite `StatementStatus::VmStep`/实际读取行计数，不是时间。

## 实测证据（匿名、可复现）

以下为仓库当前基线上本地 Windows debug 测试的实测输出（rusqlite 0.43
bundled **SQLite 3.54.1**）。VM step 为 SQLite VM 指令计数，不是墙钟时间；
合成数据完全匿名。

复现命令：

```bash
cargo test -p xref-index --lib \
  symbol_prefix_page::tests::query_plans_use_existing_symbols_name_index_and_primary_key_lookup \
  -- --nocapture
cargo test -p xref-index --test symbol_name_prefix_page -- --nocapture
```

### 查询计划（`EXPLAIN QUERY PLAN`，单元测试固化）

```text
same-name seek:        SEARCH symbols USING INDEX idx_symbols_name (name=? AND rowid>?)
first range seek:      SEARCH symbols USING INDEX idx_symbols_name (name>? AND name<?)
after-name range seek: SEARCH symbols USING INDEX idx_symbols_name (name>? AND name<?)
first open-upper:      SEARCH symbols USING INDEX idx_symbols_name (name>?)
after-name open-upper: SEARCH symbols USING INDEX idx_symbols_name (name>?)
cursor key lookup:     SEARCH symbols USING INTEGER PRIMARY KEY (rowid=?)
```

全部 seek 计划均不含 `SCAN symbols`、`USE TEMP B-TREE`；SQL 常量断言无
`OFFSET`/`COUNT(`/`LIKE`。段一计划明确包含 `name=? AND rowid>?`，即确实使用
现有 `idx_symbols_name` 的隐式 `(name,rowid)` 尾列深 seek。

### 合成同名 10k / 100k 深页容量（limit 7，小页）

同名 bucket `dup` 中 10,000 / 100,000 个不同 `symbol_id`（不同身份不合并），
另有前缀前噪声 `aaa_*`（1k / 10k）、prefix 内多 name `dupa`/`dupa_2`/`dupb`/
`dupz` 共 75 行、相邻不命中 `du`/`duo`/`duq` 与稀疏 `zz_sparse_*` 3 行。每页
`entries_returned = 7`、`candidate_rows_accessed = 8`、`outcome = Truncated`。

| 同名身份数 | 已消费位点 | 页 limit | 总 VM steps | key lookup steps | same-name steps / rows | range steps / rows |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10,000 | 1 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |
| 10,000 | 10 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |
| 10,000 | 100 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |
| 10,000 | 5,000 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |
| 100,000 | 1 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |
| 100,000 | 10 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |
| 100,000 | 100 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |
| 100,000 | 10,000 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |
| 100,000 | 90,000 | 7 | 107 | 8 | 99 / 8 | 0 / 0 |

位点 1 / 10 / 100 / 10k / 90k 的总 VM steps、各段 steps 与候选行完全相同，
不随已访问同名前缀线性增长；10k 与 100k 数据集规模下也相同。第 1/10/100 页
及 10k/90k 深位点均逐项比对独立无分页 oracle（全字段、无漏无重、key 单调）。

### limit 1 / 7 / 100 的浅位点 vs 深位点

每个数据集固定同一 limit，比较位点 1（浅）与深位点（10k 数据集 5,000；100k
数据集 90,000）；`candidate_rows_accessed = limit + 1`：

| 同名身份数 | limit | shallow VM steps | deep VM steps | candidate rows |
| ---: | ---: | ---: | ---: | ---: |
| 10,000 | 1 | 41 | 41 | 2 |
| 10,000 | 7 | 107 | 107 | 8 |
| 10,000 | 100 | 1130 | 1130 | 101 |
| 100,000 | 1 | 41 | 41 | 2 |
| 100,000 | 7 | 107 | 107 | 8 |
| 100,000 | 100 | 1130 | 1130 | 101 |

所有深页读取同一小页候选行（`<= limit + 1`），VM steps 只随本页 limit 增长
（线性于本页读取行数），不随已访问前缀增长。

### 两段切换（同名 bucket 末尾进入下一 name）独立硬上限证据（limit 7）

| 同名身份数 | 已消费位点 | 总 VM steps | key lookup | same-name steps / rows | range steps / rows | candidate rows |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10,000 | 9,997 | 123 | 8 | 48 / 3 | 67 / 5 | 8 |
| 10,000 | 10,000（桶末尾） | 123 | 8 | 15 / 0 | 100 / 8 | 8 |
| 100,000 | 99,997 | 123 | 8 | 48 / 3 | 67 / 5 | 8 |
| 100,000 | 100,000（桶末尾） | 123 | 8 | 15 / 0 | 100 / 8 | 8 |

段一填满剩余量后，段二只取剩余预算（3+5 或 0+8），两段各自不超过 `limit+1`，
合计恒为 8；段一/段二 probes、rows 与 VM steps 均分开报告，不混淆。

### 首屏/稀疏/整表遍历

- 首屏 limit 7 从 prefix 下界单次 range seek 直接跳过前面噪声：10k 与 100k
  数据集均为 `steps = 100`、`candidate_rows = 8`；
- 稀疏前缀 `zz_`（3 个匹配，limit 7）单次 range seek 返回 3 条并 Exhausted：
  10k 与 100k 数据集均为 `steps = 48`、`candidate_rows = 3`；再用 limit 1 完整
  续页遍历 `zz_` 与 oracle 全字段一致；
- 10k 与 100k 合成 `dup` 前缀（含 75 个后续不同 name 身份）以 limit 100 完整
  续页遍历全部 10,075 / 100,075 条身份，与独立无分页 oracle 全字段一致（无漏、
  无重、key 单调），每页 `candidate_rows <= 101`。

### 真实匿名 Git / SCIP A/B 固定快照

- 真实 Git A/B（临时匿名仓库，`alpha_*`、5→6 个同名 `alpha_dup` 身份，A/B
  增量 add/rename/remove）：A/B 各自完整分页遍历与 oracle 全字段一致（含跨页
  同名 `alpha_dup` limit 1/7）；B 发布后旧 A searcher 仍能翻页并重放旧 cursor；
  旧 pin、错 prefix、跨快照 cursor 均 typed 拒绝（不重 pin/不重启）；dirty
  worktree 不泄漏，CURRENT 回滚 A 后旧搜索器行为不变；旧
  `Store::search_symbols` 行为不变。
- 真实 SCIP A/B（提交的匿名 `tools/scip-fixture-cpp-dual` 两份真实 scip-clang
  artifact，origin `USE_ALPHA` / `USE_BETA` 严格导入）：B 中同一名字 `choose`
  的两个不同 `symbol_id` 身份跨页完整返回且不合并；A 旧固定快照在 B 导入后
  仍只看到自身身份；跨 pin cursor、错 pin、错 prefix 均 typed 拒绝；同 token
  重放结果稳定。

## 测试覆盖矩阵

- 输入边界与语义：非空/4096 bytes 边界（ASCII 与多字节）/4097/NUL/空前缀/
  limit 0/101/默认 20/limit 1/7/20/100；大小写敏感、`%`/`_`/`*` 普通字符、
  无 trim/归一化；NFC/NFD 不同前缀与 token 跨 prefix 不混用；非 ASCII、
  supplementary emoji U+1F600/U+1F601 邻接；全 U+10FFFF open-upper 及
  多 U+10FFFF；`alph`/`alphb`/`du`/`duo`/`duq` 等精确邻接不命中。
- 身份语义：25 个同名不同 scheme/kind/lang/container 身份不合并，orphan/
  external 无 location 身份保留，同 `(scheme,key)` 重载不重复；独立无分页
  oracle 对每个 prefix/limit 全字段逐页比对。
- 页状态与 cursor：首屏/尾页/空首屏/空续页尾页、limit+1 lookahead、
  exhausted vs truncated、无 total/exact 字段、合法 token 重放、改 page size
  从同一 key 继续不跳页、旧 token 重放、校验优先级、损坏/篡改/超长/未知版本、
  跨 pin/跨 prefix、有效 checksum 伪造的非法 key（不存在 id、name 哈希不匹配、
  prefix 外身份、canonical id 非法、sort 非法）。
- 规模与工作量：10k/100k 合成同名深位点与 limit 1/7/100、多 name 跨段、稀疏
  prefix、桶末尾两段切换、全量遍历；真实 Git A/B 与 SCIP A/B；#102 Top-K
  首屏 parity、现有 symbol 测试不回归。
