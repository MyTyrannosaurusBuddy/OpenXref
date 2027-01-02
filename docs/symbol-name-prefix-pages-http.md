# 固定快照符号名前缀可恢复续页 HTTP 适配（#319）

本票为已验收 #318 库层 `Searcher::symbol_name_prefix_page` 增加 **显式 opt-in、
只读、仅挂在 normal loaded-snapshot main router** 的 HTTP 入口：

```text
GET /api/v1/symbols/name-prefix/pages
```

它是薄适配层：不复制匹配/keyset 算法，不修改旧 `/api/v1/symbols/name-prefix`
Top-K、旧 `/api/v1/symbols` offset 分页、`/api/v1/symbols/name-substring`、
`/api/v1/symbols/name-qualified`、`/api/v1/symbols/details`、retained adapters、
CLI/MCP/context/Web 或磁盘索引格式/schema。`retained_router_supported=false`，
不加入 retained router；不宣称 Android17 全树性能。旧 #228
`symbol-name-prefix-response.schema.json` 与旧 caps 字段/语义逐字保留。

## 路由、方法与 no-write

- `GET /api/v1/symbols/name-prefix/pages`：normal loaded-snapshot main router；
  仍经共享 `run()` admission/lease/worker。
- `HEAD`：专用 handler 恒返回 `405` + `Allow: GET` + 空 body；不执行 query
  提取、pin/limit/prefix/cursor 校验、admission 或数据库工作（即使 malformed/
  未知参数亦零工作）。
- 其它非 GET 方法：`405`，空 body，无副作用。
- 错误 pin/HEAD/非法参数/超长响应均不写 `CURRENT` 或 `generations/`，不重开/
  切换 generation，不自动重试或 offset 回退。

## 请求契约

严格 **once-decoded** 白名单仅接受四个 query key：

| key | 必填 | 语义 |
|---|---|---|
| `snapshot_id` | 是 | 非空 exact loaded snapshot pin；缺失/空串 typed `400 bad_request`；任意非空不匹配（含前后空白、padded、`CURRENT`、旧代 pin）typed `409 snapshot_mismatch`；绝不 trim、不选 CURRENT、不重开。 |
| `prefix` | 是（缺失等价空串） | 字面 UTF-8 byte 前缀；缺失/空/NUL/超过 4096 UTF-8 bytes typed `400 bad_request`；无 trim、无大小写折叠、无 Unicode NFC/NFD 归一化，`%`/`_`/`*` 是普通字符；4096-byte ASCII 与多字节均合法边界。 |
| `limit` | 否 | 严格 ASCII 十进制 `1..=100`，省略默认 `20`；空、符号、分数、非数字、溢出、越界均 `400 bad_request`，绝不 clamp；合法前导零按数值解析并回显数值。 |
| `cursor` | 否 | 上页 `next_cursor` 返回的不透明 ASCII `spp1` token，`<=4096` bytes；`cursor=` 显式空值与损坏/篡改/非法 key/超长一样是 typed `400 invalid_cursor`，不是首屏。 |

未知 key（`offset`、`mount`、`page_size`、`budget` 等）、once decode 后重复
key（含 `%70refix`、`snapshot%5Fid` 等价拼写）、malformed/truncated percent、
非法 UTF-8 key/value 均于 admission 前 typed `400 bad_request`。key/value 只由
既有 extractor 按 form/percent 解码一次且校验不写回：raw `+` -> 空格，字面
`+` 用 `%2B`，字面 `%` 用 `%25`，`%2525` 一次解码后是字面 `%25` 而不会二次
解码；NFC/NFD 是不同字节字面，不去重、不归一化。

### 校验顺序与错误优先级

1. raw query 语法/once-decode 白名单、未知/重复 key、percent/UTF-8
   （typed `400 bad_request`）；
2. `snapshot_id` 显式非空（typed `400 bad_request`）；
3. 非空 pin 与 loaded snapshot 逐字节相等（typed `409 snapshot_mismatch`，
   message 为 request pin mismatch，不含 "cursor"）；
4. `limit` 严格 `1..=100`（typed `400 bad_request`）；
5. `prefix` 通过 #318 库校验（缺失/空/NUL/>4096 bytes 等 typed
   `400 bad_request`，先于 cursor 语义）；
6. cursor 完整性/版本/绑定/key：#318 库 decode 校验，adapter 仅转发；
7. 响应页 invariant 与序列化（见下）。

因此 raw 结构错误先于 pin；非空错 pin 先于 limit/prefix/cursor；limit 先于
prefix；prefix 先于 cursor。不重开、不切 CURRENT、不自动重试。

## 成功响应契约

`200 application/json` 为闭集 9 字段，由
`docs/api/schemas/symbol-name-prefix-pages-response.schema.json` 定义：

```json
{
  "snapshot_id": "gen-example",
  "prefix": "dup",
  "limit": 7,
  "continuation": false,
  "entries": [
    {
      "symbol_id": 100000,
      "name": "dup",
      "scheme": "l1",
      "kind": "function",
      "lang": "c",
      "container": null
    }
  ],
  "outcome": "truncated",
  "next_cursor": "spp1....",
  "global_no_match": false,
  "work": {
    "algorithm": "sqlite_symbols_name_keyset_two_segment_seek_v1",
    "cursor_version": 1,
    "limit": 7,
    "continuation": false,
    "cursor_key_lookup_probes": 0,
    "cursor_key_lookup_rows_accessed": 0,
    "cursor_key_lookup_sqlite_vm_steps": 0,
    "same_name_seek_probes": 0,
    "same_name_rows_accessed": 0,
    "same_name_sqlite_vm_steps": 0,
    "range_seek_probes": 1,
    "range_rows_accessed": 8,
    "range_sqlite_vm_steps": 100,
    "candidate_rows_accessed": 8,
    "entries_returned": 7,
    "sqlite_vm_steps": 100
  }
}
```

- 顶层字段与 #318 同 `snapshot_id`/`prefix`/`limit`；`continuation` 表示请求
  是否带 `cursor`（即使该页是空 exhausted 尾页也为 `true`）；`entries[]` 为
  闭集六字段 identity（`symbol_id,name,scheme,kind,lang,container`），不 join/
  过滤 location，无 location/path/total/cursor/work-in-entry 字段。
- **排序与身份**：严格 `(name UTF-8 bytes ASC, symbol_id ASC)`；同名不同
  `symbol_id` 永不合并；orphan/external 无 location 身份保留。`symbol_id` 是
  JSON integer，**保留完整 signed i64 wire 精度** `-2^63..=2^63-1`，不强制
  正数、不是 IEEE-754 safe-integer-only 契约；客户端须按精确整数解析（例如
  Python int/Rust i64/serde_json i64），不要先 round 到 binary64。`i64::MIN`、
  负 ID、`0`、`2^53+1`、`i64::MAX` 都在 schema 和真实测试中显式覆盖。
- `outcome` 仅 `exhausted | truncated`。`truncated` 要求恰好 `limit` 条
  entries 且 `next_cursor` 非空，并由 `limit+1` lookahead 证明更多身份存在
  （`candidate_rows_accessed == limit+1`）；`exhausted` 要求 `next_cursor`
  null 且 entries 长度 `<= limit`（精确 K 且无 K+1 时为合法 exhausted）。无
  `total`/精确总数，不虚构 `complete`/`truncated` 冗余字段；adapter 在序列化
  前显式 fail-closed 校验这些耦合，不一致返回 typed `500 internal`。
- `global_no_match` **仅当** `continuation=false && outcome="exhausted" &&
  entries=[]` 时为 true（完整首屏已证无匹配）；续页空 exhausted tail 为
  false（仅证明该 key 之后没有剩余，不代表全局无匹配）；truncated/非空恒
  false。
- `next_cursor` 为 opaque ASCII `spp1` token 或 null；adapter 原样转发 #318
  库 token，**禁止解析/重算/重签/当作授权或服务签发证明**。无密钥 BLAKE3
  checksum 仅用于完整性与已加载快照/prefix/key 绑定验证。成功 200 响应中若
  `next_cursor` 字节等于输入 cursor（未前进），adapter 返回 typed `500
  internal`，不提交页。
- `work` 是闭集 16 字段、可序列化且机器可验的计数契约（真实 SQLite
  `StatementStatus::VmStep`/行计数，不是时间）：
  - `cursor_key_lookup_*`（continuation 时 1 probe/1 row/>0 steps；首屏全 0）；
  - `same_name_*`（continuation 段一 `name = last AND id > last`，独立 SQL
    `LIMIT limit+1`）；
  - `range_*`（首屏 prefix range，或续页未填满时的下一 name range；续页 SQL
    `LIMIT` 只传剩余预算 `limit+1 - candidate_rows_accessed`）；
  - `candidate_rows_accessed = same_name_rows_accessed +
    range_rows_accessed = entries_returned + (outcome=="truncated" ? 1 : 0)
    <= limit+1`，各段 rows 各自 `<= limit+1`；
  - `sqlite_vm_steps = cursor_key_lookup_sqlite_vm_steps +
    same_name_sqlite_vm_steps + range_sqlite_vm_steps`；probe 与 steps 的零/正
    关系、`range_seek_probes` 与段一是否填满 lookahead 的关系均由 schema
    semantic checker 与 Rust 测试强制。

## 响应字节上限

固定上限 `2097152` bytes（2 MiB）。完整闭集对象构建并序列化后判超限；超限
返回 typed `413 response_too_large` 闭集 error envelope（仅
`error/code/retryable`，`retryable=false`），**不返回半页/entries/work/
next_cursor**；adapter 无状态、无 cursor 推进/缓存。实际测试以 >2 MiB 的
symbol name 命中 prefix 验证 413；同一进程随后正常请求不受影响。

## Cursor 错误映射与区别

| 条件 | HTTP | code | 说明 |
|---|---:|---|---|
| raw query 未知/重复/编码错、缺失/空 pin、limit 非法、prefix 缺失/空/NUL/超长 | 400 | `bad_request` | 结构错误先于 pin；pin 后 limit→prefix→cursor |
| request `snapshot_id` 非空但不等于 loaded | 409 | `snapshot_mismatch` | message 为 snapshot pin mismatch（非 cursor）；先于 limit/prefix/cursor |
| cursor token pin 不等于 loaded（request pin 已匹配） | 409 | `snapshot_mismatch` | message 明确为 **cursor snapshot pin mismatch**，区别于加载代不匹配；不重开/不切 CURRENT |
| cursor 指向不同 literal prefix | 409 | `cursor_prefix_mismatch` | 同 pin 不同 prefix 绑定失败 |
| cursor 空/malformed/篡改 checksum/超长/不存在 id/name hash 不符/prefix 外 key | 400 | `invalid_cursor` | #318 `InvalidCursor`/`InvalidCursorKey`/`CursorTooLarge` 映射 |
| cursor 版本 `sppN`, N!=1 | 400 | `unsupported_cursor_version` | 版本绑定失败 |
| 序列化成功页 > 2097152 bytes | 413 | `response_too_large` | 无 partial 200/entries/work/next_cursor |
| storage/serialization/adapter invariant 失败 | 500 | `internal` | 脱敏 generic message，不透传 SQL/路径/环境/库原文 |
| admission 排队超时 | 503 | `busy` | 标准 `{error,code,retryable:true}` + `Retry-After` |

所有 typed 校验失败均 fail-closed，不降级为 `200 exhausted`/空页/旧 Top-K
fallback；cursor 仅作 continuation 位置，不是授权凭据。

## Capabilities、OpenAPI 与 Schema

新 endpoint 默认始终挂载于 normal main router（非 retained/CLI/MCP/Web/
context），因此默认 capabilities 从 36 endpoints / 34 features / 76 limits
变为 **37 endpoints / 35 features / 76 limits**（三条可选 mount 路由全注册
时最多 40 endpoints / 38 features / 76 limits）：

- `endpoints` 增加 `/api/v1/symbols/name-prefix/pages`；
- `features.symbol_name_prefix_pages = true`；
- 新闭集 detail `symbol_name_prefix_pages`：`enabled=true`、`endpoint`、
  `http_only_opt_in=true`、`retained_router_supported=false`、
  `limit_default=20`、`limit_max=100`、`prefix_max_bytes=4096`、
  `cursor_max_bytes=4096`、`cursor_version=1`、
  `response_bytes_max=2097152`、`outcomes=["exhausted","truncated"]`、
  `cursor_binding=["snapshot_id","prefix","sort_order","last_key","cursor_version"]`、
  16 项 `work_fields`、`candidate_rows_max_formula="limit+1"`、`limitation`；
- **不新增顶层 `limits` key**（保持 76 项），保留旧 #228
  `symbol_name_prefix_limit_default=20`/`symbol_name_prefix_limit_max=100`
  与其他旧 limit 字段；旧 `/api/v1/symbols/name-prefix` 响应/schema 逐字不变。

OpenAPI 新增 GET/HEAD path、参数、响应与错误码；新 schema
`docs/api/schemas/symbol-name-prefix-pages-response.schema.json` 用 Draft2020-12
闭集约束并附负控；`error.schema.json` 沿用既有错误码集合（无新造错误码）。
独立 semantic checker `check_symbol_name_prefix_pages_data_semantics` 与
schema 负控测试覆盖闭集、UTF-8 byte 前缀、i64、排序/唯一身份、outcome/
next_cursor/global_no_match/work 耦合与 cursor token 格式/pin/key 编码绑定；
本地 checker 不验证 checksum 密码学真值或实际 SQLite 行真实性，由 #318 库 +
Rust/Python 真实 SQLite oracle/真实 TCP 测试覆盖；unkeyed checksum 永不作
授权/服务签发证明。

## 测试与实际可复现工作量证据

新增/扩展测试：

- `crates/xref-server/tests/symbol_name_prefix_pages.rs`：真实匿名临时 Git
  A/B + 真实提交的匿名 SCIP `tools/scip-fixture-cpp-dual` A/B（strict import）
  + 独立无分页 SQLite oracle + #318 library 逐字段/序列化字节 parity；真实
  本地 TCP（实际 axum server）上覆盖 rich Unicode/percent/space/NFC/NFD/max
  scalar/边界/同名身份/空尾页/错误优先级/HEAD/旧路由 regression/no-write。
- 同文件 synthetic dense 10k/100k：真实 HTTP output cursor 全量遍历（10k:
  10,020 identities/101 pages；100k: 100,020 identities/1001 pages，limit=100），
  每页候选 <=101；实测 10k 与 100k 的 `limit=100` 首屏 `1123` VM steps，
  纯同名 continuation 恒 `1130`（key lookup 8 + same-name 1122），bucket 末尾
  跨段 continuation `1146`（+range lookahead），不随已访问前缀增长；全部页
  entries 与独立 SQLite oracle 逐项一致（无漏无重/key 单调）。同文件 high
  `i64` 同名 ID（>2^53、`i64::MAX` 邻域）后接低 ID 后继 name 的 K/K+1 跨桶
  output-cursor 遍历证明不把前 name ID 下界带到后 name；`i64::MIN`/负/0/
  `2^53+1`/`i64::MAX` 原始 JSON 十进制与解析值一致。
- `tools/test_api_v1_schema.py` 新增 `SymbolNamePrefixPagesSchemaContractTest`
  （schema 正/负控、semantic 负控、OpenAPI/capabilities/docs 契约）与
  `SymbolNamePrefixPagesHttpSchemaTest`（**实际 `xref serve` 进程 + 真实 TCP**
  + 真实匿名 Git A/B + 实际 SCIP A/B 导入（同 name 不同 raw 身份、旧 pin/cursor
  隔离）+ 注入 dense 10k/高 i64 低后继/Unicode/长 name/2 MiB 超限行；完整
  SQLite oracle 逐项对拍、output-cursor 深页、旧 pin/错 prefix/重放/改 page
  size/旧路由/capabilities/no-write；证明实际 binary 与 schema 契约）。

复现：

```bash
cargo test --locked -p xref-server --test symbol_name_prefix_pages -- --nocapture
cargo test --locked -p xref-server --lib symbol_name_prefix_pages_error_mapping_invariants_and_sanitized_cap
cargo test --locked -p xref-index --test symbol_name_prefix_page
XREF_BIN=target/release/xref python3 tools/test_api_v1_schema.py \
  SymbolNamePrefixPagesSchemaContractTest -v
XREF_BIN=target/release/xref python3 tools/test_api_v1_schema.py \
  SymbolNamePrefixPagesHttpSchemaTest -v
```

## MCP sibling（#320 `openxref_symbols_prefix_pages`）

#320 新增独立只读 MCP stdio 工具 `openxref_symbols_prefix_pages`，仅薄适配本
HTTP 端点；旧 `openxref_symbols_prefix` Top-K、其它 tools、旧 HTTP/库、context
batch、retained/default serving、Web 与索引格式不变。闭集 input schema：
required raw 非空 `snapshot_id` 与 literal UTF-8 非空 <=4096 bytes 无 NUL
`prefix`，optional omitted-only strict integer `limit` 1..=100 default 20 与
optional omitted-only 非空 ASCII opaque `cursor` <=4096 bytes。非法/未知/重复
结构参数本地 typed 400 `bad_request` 零 backend GET（含 duplicate JSON key）；
合法调用恰一次 GET，query 顺序 `snapshot_id,prefix[,limit][,cursor]`、各一次
编码、cursor 原样透传不解析/不重算。成功闭集 9 字段 response 直接作为
`structuredContent`/`response`（无 wrapper，text JSON 相等），fail-closed
校验 pin/prefix/limit/continuation echo、6 字段 entries（完整 signed i64 wire
精度、prefix membership、strict `(name UTF-8 bytes, symbol_id)` 顺序/唯一
ID）、outcome/next_cursor/global_no_match 与 16 字段 work 关系；200 wrong
pin -> typed 409 `snapshot_mismatch` + re-pin hint，input cursor 与 next_cursor
原始字节相同 -> typed internal（不解析输入）；旧 Top-K 200/HTML/畸形 response
fail-closed internal 不降级，backend typed 400/409/413/500/503 原样透传
`_meta.http_status`/retryability。真实匿名 Git/SCIP A/B + actual TCP + raw MCP
stdio、dense 10k/100k、高 i64/低后继、Unicode/NFC/NFD、长 name/413、精确
2,097,152/2,097,153 响应字节边界与 no-write 证据见
`crates/xref-cli/tests/mcp_symbols_prefix_pages_serve.rs` 与
`tools/test_api_v1_schema.py`；官方 SDK 1.27.0 真实 Git A/B 覆盖见
`tools/verify_mcp_sdk_interop.py`（29 tools、131 checks、A=156/B=146）。
