# 固定快照单字面全文检索可恢复库层续页（#314）

本票在 `xref-index` 库层增加 **opt-in、仅针对单个非空 legacy 字面模式的
可恢复分页入口**，用于在不改变旧 `search*`、HTTP `offset<=10000`、每文件
`PER_FILE_MATCH_CAP=500`、CLI/Web/MCP/context 与磁盘索引格式的前提下遍历完整
结果。它不是提高旧 cap；#314 本身不新增 HTTP 接口；后续 #315 仅在
normal loaded-snapshot HTTP main router 增加独立 opt-in 适配
`GET /api/v1/search/literal`（见 `docs/search-literal-http.md`），不接入
retained/CLI/MCP/context，不改本库层 API/语义；后续 #316 仅增加独立只读 MCP
薄客户端、#317 仅增加 Web 显式 `Literal (paged)` 薄消费模式（见
`docs/web-literal-paged-search.md`），均不改本库层。不新增 server
session/cache，不在每页物化或丢弃前页命中，不宣称 Android17 全树/性能收益。

## API 与类型

```rust
Searcher::search_literal_fulltext_page(
    &self,
    snapshot_id: &str,
    q: &Query,
    request: LiteralSearchRequest,
) -> Result<LiteralSearchPage, LiteralSearchError>

Searcher::search_literal_fulltext_page_with_deadline(
    &self, snapshot_id: &str, q: &Query, request: LiteralSearchRequest,
    deadline: Option<Instant>,
) -> Result<LiteralSearchPage, LiteralSearchError>

Searcher::search_literal_fulltext_page_with_checkpoint(
    &self, snapshot_id: &str, q: &Query, request: LiteralSearchRequest,
    check_deadline: &mut dyn FnMut() -> bool,
) -> Result<LiteralSearchPage, LiteralSearchError>
```

类型同时从 `xref_index::search` 与 crate 根部导出：

- `LiteralPatternKind { Substring, Phrase }`：必须与 legacy query 的单个
  `Pattern::Substring` 或 `Pattern::Phrase` 精确对应；
- `LiteralSearchRequest { limit, cursor, budget }`（`Default`：limit=100、
  cursor=None、default budget；`first_page(limit)` / `with_cursor(limit, token)`）；
- 常量：`DEFAULT_LITERAL_SEARCH_LIMIT=100`、`MAX_LITERAL_SEARCH_LIMIT=200`、
  `MAX_LITERAL_SEARCH_QUERY_BYTES=4096`、`MAX_LITERAL_SEARCH_CURSOR_BYTES=4096`、
  `LITERAL_SEARCH_CURSOR_VERSION=1`、`LITERAL_SEARCH_ALGORITHM=
  fixed_snapshot_literal_fulltext_resumable_regex_v1`；
- `LiteralSearchPage { snapshot_id, literal, pattern_kind, case_sensitive, limit,
  hits, outcome, next_cursor, work }`，`hits` 复用 legacy `SearchHit`；
- `LiteralSearchOutcome { Exhausted, HasMore, BudgetExhausted }`：
  - `Exhausted`：候选顺序已真正到达该页恢复范围末尾，`next_cursor=None`；
    **仅当该页 `request.cursor=None`（完整首屏）且 empty hits 时**才是该固定快照/
    查询的全局 proven no-match。由 continuation cursor 恢复的 `Exhausted` 空尾页
    仅表示该恢复点之后没有剩余命中，不表示全查询无匹配（前页可能已返回命中）；
  - `HasMore`：已返回 `limit` 条，并用第 `limit+1` 个 lookahead 命中证明仍有
    后续，`next_cursor=Some`；
  - `BudgetExhausted`：触达某项 per-page work budget，不能冒充无结果。有返回
    命中时 `next_cursor=Some`（严格要求前进到最后一个已返回命中之后）；零命中
    时 `next_cursor=None`（不发零命中续页 cursor）；库层调用方可用更大预算重试
    同一 cursor，但 #315 HTTP 入口服务端预算固定不可调，该零命中终止页禁止循环
    重试（见 `docs/search-literal-http.md`）；
- `LiteralSearchError`：`SnapshotMismatch`、`UnsupportedQueryShape`、
  `InvalidQueryLiteral`、`InvalidLimit`、`InvalidCursor`、
  `UnsupportedCursorVersion`、`CursorSnapshotMismatch`、`CursorQueryMismatch`、
  `CursorCaseMismatch`、`NonAdvancingCursor`、`CursorPositionInvalid`、
  `CursorTooLarge`、`DeadlineExceeded { scanned_files, candidate_files }`、
  `ContentMissing`、`Search`。所有失败 fail-closed，绝不降级为空 `Exhausted`。

校验优先级：显式 `snapshot_id` 精确等于 loaded snapshot（否则
`SnapshotMismatch`）→ limit 1..=200（`InvalidLimit`）→ query 形状/字面长度 →
cursor 完整性/绑定/位置。

## Query 形状与语义

仅接受恰好一个 `QueryTerm::Pattern(Pattern::Substring(_) | Pattern::Phrase(_))`
且字面非空、UTF-8 字节数 <=4096；保留 `case_sensitive` 默认 false 与显式 true。
以下全部 typed `UnsupportedQueryShape`/`InvalidQueryLiteral` 拒绝且不删除/转义
条件、无 fallback：regex、多 pattern、`file:`/`lang:`/`sym:`/`-path:` 过滤、
空/无 pattern、空 phrase、超长字面。AST 与 mount selector 不在本入口参数形状内，
不会被静默接受。

匹配与 legacy 单字面完全一致：

- 编译同一 `RegexBuilder::new(&regex::escape(literal))
  .case_insensitive(!case_sensitive).multi_line(true).size_limit(10 MiB)`；
  非重叠 `find_iter` 语义（如 `aaaa` 在 `aaaaaaaa` 只命中 byte 0 与 4）；支持
  Unicode simple case-fold（Kelvin `U+212A`、长 s `U+017F`、`é`/`É` 等）、
  多字节、emoji、CRLF、phrase 与显式大小写；
- 候选规划复用 legacy 单 pattern 规则：`!case_sensitive && !literal.is_ascii()`
  用 `Constraint::All`；否则 `candidate::literal`；case-insensitive 且候选为有限
  集合时并入快照预计算 `non_ascii_doc_ids` 作为可证明 superset（无 recall 损失）。
  planner 每页重建，其工作量在 `work` 中如实计数；
- 命中顺序为 `path` UTF-8 字节序，然后半开 `start_byte/end_byte`（单文件内为非
  重叠 start 递增）；`SearchHit` 的 `line/col/text/kind/highlight_start/highlight_end`
  与 legacy 相同（共享 snippet/坐标实现；长行 >200 也保持 legacy ellipsis
  snippet 与 UTF-16 highlight 规则）；
- 捕获契约：pipeline 已跳过 NUL/二进制/非法 UTF-8（`SkipReason::Encoding`），
  捕获快照文件均为 valid UTF-8，位置/byte 与 legacy 完全一致；对人为注入的
  legacy 非法字节内容仍按 legacy 的 `String::from_utf8_lossy` 文本呈现，但
  本票的 cursor byte 上界与续页保证只针对正常捕获的 valid UTF-8 快照，不新增
  编码转换或归一化。

## 有界 continuation 与严格前进

`next_cursor` 是自包含 ASCII token，格式版本前缀 `lsf1`，绑定：

```
lsf1.<pin_hex>.<query_hash_hex>.<s|p>.<0|1>.<from_rank>.<from_byte>.<next_rank>.<next_byte>.<checksum_hex>
```

- `pin_hex`：loaded snapshot id 字节的小写 hex；
- `query_hash_hex`：字面 UTF-8 字节的 BLAKE3 hex；`s|p` 绑定 Substring/Phrase；
  `0|1` 绑定 case_sensitive；
- `from_rank/from_byte` 为本页开始位置，`next_rank/next_byte` 为下一页恢复位置
  （global immutability `file_scan_order` rank 与 UTF-8 lossy 文本内 byte offset）；
- `checksum_hex`：前 9 字段的 BLAKE3 hex；token 总长硬上限 4096 bytes，超限
  `InvalidCursor`/`CursorTooLarge`。

解码校验：长度/ASCII/字段数/hex/十进制 canonical/checksum → 版本（`lsf2...` 等
返回 `UnsupportedCursorVersion`）→ pin 绑定（`CursorSnapshotMismatch`）→
literal+pattern kind（`CursorQueryMismatch`）→ case（`CursorCaseMismatch`）→
rank 范围/offset 上界/字符边界（`CursorPositionInvalid`）→
`next > (from_rank, from_byte)` 否则 `NonAdvancingCursor`。同 token 重放同一页
稳定（确定性 hits/outcome/work/next_cursor）；顺序消费返回的 `next_cursor` 时
每页严格前进，已返回命中不重复、不重算：

- 恢复扫描从 `next_byte` 的 slice 开始，不会从文件头重新枚举前页命中；
- `HasMore` 的 lookahead 命中未在本页返回，下一页重新观察到它作为首个返回命中
  属于下页新命中，不是前页命中重算；`work.recomputed_previous_page_hits` 恒为 0；
- 无服务端 session/cache/跨请求状态，不在内存累积前页 hits；每页只保留至多
  `limit` 条当前 hits、当前候选 rank 排序与当前文件临时 line table。

## 页工作预算与诚实状态

`LiteralSearchBudget`（默认 `DEFAULT_LITERAL_SEARCH_BUDGET`，每项可显式收紧）：

- `max_candidate_metadata_files`（默认 100,000）、
  `max_candidate_metadata_bytes`（默认 64 MiB，按访问到的候选 `path.len()` 字节
  累加）；
- `max_content_read_bytes`（默认 512 MiB，按实际读取的 captured content pack
  字节）；
- `max_regex_evaluated_bytes`（默认 512 MiB，按交给 evaluator 的文件后缀 slice
  长度保守预扣，避免越过硬预算）；
- `max_matches_generated`（默认 1,000,000，包含 `limit+1` lookahead 与因
  position/line-table 预算停止前已生成但未返回的匹配）；
- `max_position_conversions`（默认 200，最多返回 hits 的 snippet/行列/UTF-16
  转换数）；
- `max_line_table_bytes`（默认 512 MiB，按本页实际构建 line table 的整文件文本
  字节；line table 不跨页缓存，重建成本如实计入）。

每项预算都在工作发生前检查，实际使用量不会越过上限；任一 cap 命中时 `outcome=
BudgetExhausted` 且 `work.budget_exhausted_kind=Some(...)`，不会是 `Exhausted`
或空 no-match。零命中 `BudgetExhausted` 不发 cursor；有返回命中的部分页 cursor
严格指向最后返回命中之后。`DeadlineExceeded` 通过 cooperative checkpoint 在
pin/query/cursor typed 校验之后的 planner 前、planner 后、文件/metadata/匹配/
位置边界及最终成功页提交前触发（覆盖空候选、HasMore、BudgetExhausted、
Exhausted），返回 typed error，绝不返回部分页或空 no-match。错误优先级保持
pin/query/cursor 校验先于 deadline gate。

`LiteralSearchWork` 字段（全部是语义工作量，不是时间）：

- `algorithm`, `cursor_version`, `limit`, `full_scan`,
  `non_ascii_superset_applied`, `candidate_planner_runs`（每页 1）；
- `candidate_files`（保守候选 superset 大小）、`candidate_order_rank_lookups`/
  `candidate_order_sorted_files`（有限候选的 rank 排序，full scan 为 0）；
- `candidate_metadata_files`/`candidate_metadata_bytes`；
- `scanned_files`、`content_read_files`、`content_read_bytes`、
  `content_decoded_bytes`（UTF-8 lossy 校验字节）；
- `regex_evaluated_bytes`、`matches_generated`、`position_conversions`、
  `entries_returned`、`line_table_builds`/`line_table_bytes`、
  `recomputed_previous_page_hits`（0）、`budget_exhausted_kind`。

## 限制

- 本库层条目仅单字面模式；不扩展旧 HTTP/CLI/旧 Web/MCP/context，不修改旧
  `GET /api/v1/search` 或自动分页；#315 的独立
  `GET /api/v1/search/literal` 适配层仅显式使用本库层分页，不提供 retained/
  CLI/MCP/context 支持；#316 MCP、#317 Web `Literal (paged)` 只作显式薄消费者，
  不改变本库层/旧模式；未支持 query 形状全部 typed reject，不 fallback。
- 旧 `Searcher::search*`、HTTP `offset<=10000`、`PER_FILE_MATCH_CAP=500` 与
  API/CLI/Web/MCP/context 行为逐字节不变；无 index format 变更。
- 每页允许重建候选 planner、内容解码与 line table，实际成本已计量；未声称
  消除它们或优化稀疏/大库；不凭合成 fixture 声称 Android17 性能。

## 真实 Git fixture、测试与公开脱敏证据

`crates/xref-index/tests/literal_fulltext_resumable.rs` 使用匿名临时真实 Git
repo（fixture A/B 固定 commit SHA：`1d2170b92c17eed9e48708ff214f7e5dcdcce773`
与 `9f91c7a36b1663ddd461a06527b8193c590e8d2e`），包含：

- `a_dense/dense.txt`：1,250 行命中（含 `needle dense_needle`，突破旧 500/文件
  cap 与 >1,200 单文件命中要求）；旧 `search(limit=1000)` 仍只返回前 500 条、
  `truncated=true`，且与独立 oracle 前 500 条字段完全一致；
- `b_bulk/bulk_00..09.txt`：10×1,000 命中；全局 `needle` oracle 在 A 为 11,251
  条（>10,000），B 为 11,252 条；短字面 `zz` 全扫覆盖空/零命中文件并证明
  无 cursor 首屏的 `Exhausted` 空页；
- `c_sparse/empty.txt`、`c_sparse/one.txt`、`c_sparse/two.txt`、`d_boundary`/
  `e_boundary` 各 10 命中（`boundary_needle` 恰好跨文件边界分页）；单命中查询
  `generation_marker_alpha` 在 `max_matches_generated=1` 下先返回 1 个命中 +
  `BudgetExhausted` cursor，继续 cursor 得到合法空 `Exhausted` 尾页（仅证明剩余
  范围耗尽，不是全局无匹配），与无 cursor 首屏空 `Exhausted` 对照；
- `f_unicode/unicode.txt`、`kelvin_only.txt`、`shared_only.txt`：Kelvin
  U+212A、长 s U+017F、多字节、emoji、CRLF、NFC/NFD、phrase、大小写；
- `g_overlap/overlap.txt`（`aaaa` 非重叠 0/4）、`h_phrase/phrase.txt`、
  `i_long/long.txt`（>200 字符 snippet/highlight 与 legacy 精确对拍）；
- 独立无 cap oracle：`git show` raw blob + 不设 per-file/global cap 的
  regex/byte matcher 逐 `SearchHit` 字段对拍；测试页大小 1/7/200，完整遍历
  无漏无重；A/B 固定 generation 与 B 后 dirty live 修改不泄漏；tokens 错
  pin/query/kind/case/version/checksum/非前进/越界/非 UTF-8 边界负控；deadline
  负控覆盖零命中有限候选的 planner 前/后检查、已过期 `Instant::now()`、以及
  HasMore/BudgetExhausted（含零命中）/Exhausted 的最终成功页提交 gate，并含
  未过期对照与错误优先级；每类 budget 负控与恢复、部分页严格前进、合法空
  continuation `Exhausted` 尾页与首屏 no-match 对照（共 10 项测试）。

复现命令：

```sh
cargo fmt --all -- --check
cargo clippy --locked -p xref-index --tests -- -D warnings
cargo test --locked -p xref-index --test literal_fulltext_resumable
cargo test --locked -p xref-index --lib search
# 查看公开脱敏 counters/wall/RSS 探针输出（不包含本机路径/用户名）
cargo test --locked -p xref-index --test literal_fulltext_resumable \
  literal_resumable_work_evidence_reports_wall_and_rss_separately -- --nocapture
```

一次本地 debug 构建的公开脱敏探针输出（`dense_needle`，limit=7，前 100 页；
wall/RSS 随机器/负载变化，counters 确定；fixture raw blob 由真实 Git 生成）：

| page | candidate_files | candidate_metadata_bytes | content_read_bytes | regex_evaluated_bytes | matches_generated | position_conversions | entries_returned | line_table_builds | line_table_bytes | recomputed_previous_page_hits | wall_ns |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 4 | 17 | 37500 | 37500 | 8 | 7 | 7 | 1 | 37500 | 0 | 2374700 |
| 10 | 4 | 17 | 37500 | 35611 | 8 | 7 | 7 | 1 | 37500 | 0 | 1305500 |
| 100 | 4 | 17 | 37500 | 16711 | 8 | 7 | 7 | 1 | 37500 | 0 | 1394000 |

该次 100 页总 wall=156 ms；进程物理内存（RSS/Working Set，`memory_stats`）
before=29,982,720 bytes、after=31,694,848 bytes、delta=1,712,128 bytes，与
work counters 分开记录。解释：候选 planner 每页重建（`candidate_files=4`
恒定）；当前 dense 文件每页读取/解码并重建整文件 line table（`content_read_bytes`
与 `line_table_bytes` 恒定 37,500，未声称消除）；evaluator 后缀从 cursor offset
开始，故深页 `regex_evaluated_bytes` 不增反降（16,711 <= 37,500）；每页只产生
`limit+1=8` 个匹配、7 次位置换算/返回、0 前页命中重算。RSS 增量来自测试进程
临时索引/解析分配，不作为搜索内存量或 Android17 性能结论。

旧 `search*`/HTTP 入口回归：本改动未触碰 `search_with_*`、server offset 10000
校验或任何 HTTP/CLI/Web/MCP/context 文件；`literal_fulltext_resumable` 内对
legacy 500 cap、exact `SearchHit` 前缀、A/B dirty 固定快照与 legacy 空结果做
对照，完整 workspace 测试与六项 exact CI（`ci` 的 web/package/proxy/
rust ubuntu/rust windows 与 `ci-macos` 的 rust-macos）由交付提交运行。
