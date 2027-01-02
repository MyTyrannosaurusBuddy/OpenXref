# 固定快照单字面全文可恢复分页 HTTP 适配（#315）

本票为已验收的 #314 库层 `Searcher::search_literal_fulltext_page*` 增加一个
**显式 opt-in、只读、仅挂在 normal loaded-snapshot main router** 的 HTTP 入口
`GET /api/v1/search/literal`。它是薄适配层：不实现/复制匹配器，不接受调用方
预算，不改变旧 `GET /api/v1/search`、`GET /api/v1/search/ast`、retained
router、CLI、context、旧 Web 模式、mount selector、query 语法或磁盘索引格式
（`INDEX_FORMAT=22` 不变）。它不被加入 retained adapters，也不宣称这些入口
支持本能力。后续 #316 仅增加一个独立只读 MCP 薄适配 `openxref_search_literal`
消费本路由；#317 仅增加 Web 显式独立 `Literal (paged)` 薄消费模式（见下方
Web sibling）；HTTP 契约/能力/索引/旧工具/旧 Web 模式均不改变。

## 路由与方法

- `GET /api/v1/search/literal`：登记在 normal main router；不新增 server
  enable flag，客户端显式选择该独立路径。
- `HEAD`：专用 handler 恒返回 `405` + `Allow: GET` + 空 body；不执行 query
  提取、pin/limit/query/cursor 校验、admission、搜索、存储或副作用（即使
  malformed/未知参数亦零工作）。
- 其它非 GET 方法：`405`（无写入）。
- 仍经共享 `run()` admission/lease/worker 与固定执行期限；无新 session/cache/
  跨请求状态。

## 请求契约

严格 once-decoded 白名单仅接受四个 query key：

| key | 必填 | 语义 |
|---|---|---|
| `snapshot_id` | 是 | 非空 exact loaded snapshot pin；缺失/空串 typed `400 bad_request`；任意非空不匹配（含前后空白、`CURRENT`、旧代 pin）typed `409 snapshot_mismatch`；绝不 trim、不自动选 CURRENT、不回退其它代。 |
| `q` | 是（缺失等价空串） | 只允许 #314 legacy `parse_query` 的单个 `Pattern::Substring` 或 `Pattern::Phrase` 非空字面（UTF-8 bytes `<=4096`），保留 default case-insensitive 与显式 `case:yes/true/sensitive/on`；regex、多 pattern、`file:`/`lang:`/`sym:`/`-path:` 过滤、空 query/空 phrase、超长字面均 typed `400 bad_request`；不 trim、不做 Unicode 归一化、不二次解码。 |
| `limit` | 否 | 严格 ASCII 十进制整数 `1..=200`，省略默认 `100`；空、符号、分数、非数字、溢出、越界均 `400 bad_request`，绝不 clamp。 |
| `cursor` | 否 | 上页 `next_cursor` 返回的不透明 `lsf1` token，ASCII `<=4096` bytes；只是 continuation binding，不是授权凭据。 |

未知 key（含 `offset`、`mount`、`scope_evidence`、`kind`、`literal`、
`page_size`、任意预算上调/别名如 `budget`、`max_content_read_bytes` 等）、
once decode 后的重复 key（含 `%71` 等价 `q`）、malformed percent、truncated
escape、非法 UTF-8 值/键均 typed `400 bad_request` 于 admission 前拒绝。
key/value 由既有 extractor 按 form/percent 规则只解码一次，校验不写回：
raw `+` 为空格（字面 `+` 须 `%2B`，字面 `%` 须 `%25`，`%2520` 一次解码后是
字面 `%20` 而不会再变成空格）；Unicode 按字节保留；NFC 与 NFD 是不同字面
（不去重、不归一化）。

### 校验顺序

1. raw query 语法/once-decode 白名单、重复 key、percent/UTF-8（typed 400）；
2. `snapshot_id` 必须显式且非空（typed 400）；
3. 非空 pin 与 loaded snapshot 逐字节相等（typed 409 `snapshot_mismatch`）；
4. `limit` 严格 `1..=200`（typed 400）；
5. legacy query 形状/字面长度（typed 400）；
6. cursor 完整性/版本/绑定/位置（见错误表）；
7. 共享执行期限 gate（planner 前/后、文件/匹配/位置边界、最终页提交、
   adapter 渲染前与 serialization 后），过期 typed `504 search_deadline_exceeded`。

因此 raw 语法/编码错误先于 pin；错 pin 先于 limit/query/cursor；limit 先于
query/cursor；query 先于 cursor；typed 校验错误优先于 deadline，且 deadline
绝不返回部分 200。

## 成功响应契约

`200 application/json` 为闭集 14 字段（`docs/api/schemas/search-literal-response.schema.json`）：

```json
{
  "snapshot_id": "gen-example",
  "literal": "needle",
  "pattern_kind": "substring",
  "case_sensitive": false,
  "limit": 100,
  "continuation": false,
  "global_no_match": false,
  "hits": [
    {
      "path": "src/a.txt",
      "kind": "match",
      "text": "needle",
      "start_byte": 0,
      "end_byte": 6,
      "line": 1,
      "col": 1,
      "highlight_start": 0,
      "highlight_end": 6
    }
  ],
  "outcome": "exhausted",
  "next_cursor": null,
  "continuable": false,
  "budget_exhausted_reason": null,
  "coordinates": {
    "byte_offset_unit": "utf8_bytes",
    "byte_offset_base": 0,
    "byte_range": "half_open",
    "line_base": 1,
    "column_unit": "utf8_bytes",
    "column_base": 1,
    "highlight_unit": "utf16_code_units",
    "highlight_base": 0
  },
  "work": {
    "algorithm": "fixed_snapshot_literal_fulltext_resumable_regex_v1",
    "cursor_version": 1,
    "limit": 100,
    "full_scan": false,
    "non_ascii_superset_applied": false,
    "candidate_planner_runs": 1,
    "candidate_files": 0,
    "candidate_order_rank_lookups": 0,
    "candidate_order_sorted_files": 0,
    "candidate_metadata_files": 0,
    "candidate_metadata_bytes": 0,
    "scanned_files": 0,
    "content_read_files": 0,
    "content_read_bytes": 0,
    "content_decoded_bytes": 0,
    "regex_evaluated_bytes": 0,
    "matches_generated": 0,
    "position_conversions": 0,
    "line_table_builds": 0,
    "line_table_bytes": 0,
    "entries_returned": 0,
    "recomputed_previous_page_hits": 0,
    "budget_exhausted_kind": null
  }
}
```

字段语义：

- `snapshot_id`：实际 loaded generation pin 回显；`literal`/`pattern_kind`
  (`substring|phrase`)/`case_sensitive`/`limit`：实际解析及请求限额回显。
- `hits`：直接由 #314 `LiteralSearchPage.hits`（legacy `SearchHit`）构造，
  **不重读源文件、不重算位置/UTF-16**。顺序为 path UTF-8 字节序，再按半开
  `start_byte/end_byte`；同文件命中非重叠。字段闭集：
  `path, kind("match"), text, start_byte, end_byte, line, col,
  highlight_start, highlight_end`。
- 坐标契约明确写入每响应 `coordinates`：
  - `start_byte`/`end_byte`：捕获内容内 0-based、half-open 原始 **UTF-8 字节**
    偏移（不是字符/UTF-16 偏移）；
  - `line`：1-based display 行号（仅 `\n` 换行，CRLF 的 `\r` 留在前一行）；
  - `col`：行内 1-based **UTF-8 字节列**（不是 UTF-16 code units）；
  - `highlight_start`/`highlight_end`：相对返回 `text` snippet 的 0-based
    half-open **UTF-16 code units**，不可见时两者均为 `null`；不把行/列谎称
    UTF-16。
- `continuation`：请求是否带输入 cursor。
- `outcome`：
  - `exhausted`：该页恢复范围到达末尾，`next_cursor=null`；
  - `has_more`：返回恰好 `limit` 条并用第 `limit+1` 个 lookahead 命中证明
    仍有后续，`next_cursor` 非空；
  - `budget_exhausted`：固定 per-page 预算命中；不能冒充 exhausted/no-match。
- `next_cursor` / `continuable`：`continuable` 恒等于 `next_cursor != null`；
  token 为 bounded `lsf1` 格式（绑定 snapshot pin、literal hash、pattern
  kind、case、位置与 checksum），最大 4096 bytes。
- `global_no_match`：**仅当** `continuation=false && outcome=exhausted &&
  hits=[]` 时为 `true`（完整首屏已证全局无匹配）。continuation 空 exhausted
  尾页只有 `global_no_match=false`（仅证明恢复点之后无剩余命中，不宣称全查询
  无匹配）；零命中 `budget_exhausted` 永远为 `false`。
- `budget_exhausted_reason` / `work.budget_exhausted_kind`：仅
  `budget_exhausted` 时非空且等于七项固定预算 kind 之一；否则均为 `null`。
- 零命中 `budget_exhausted`（无 cursor）时 `next_cursor=null`、
  `continuable=false`：该请求为终止态，此 token 无法继续，且服务端预算固定、
  不可上调，客户端**不得循环重试**同一 cursor + 固定预算。有返回命中的
  budget partial 才有 `next_cursor` 并严格从最后返回命中之后恢复。
- 不返回 `total`。

### Work 与固定预算

`work` 完整回显 #314 的 23 字段语义 counters；`candidate_planner_runs=1`、
`entries_returned=hits.len()`、`position_conversions=hits.len()`、
`recomputed_previous_page_hits=0`。每页都如实计入候选 planner 重建、
candidate metadata、内容读取/解码、regex 评估字节、生成命中（含 lookahead）、
位置/snippet 转换与 line-table 重建（不跨页缓存）；不会重算已返回前页命中。

服务端固定使用 `DEFAULT_LITERAL_SEARCH_BUDGET`，query 参数无法放宽：

| budget | 固定值 |
|---|---:|
| `max_candidate_metadata_files` | 100000 |
| `max_candidate_metadata_bytes` | 67108864 (64 MiB) |
| `max_content_read_bytes` | 536870912 (512 MiB) |
| `max_regex_evaluated_bytes` | 536870912 (512 MiB) |
| `max_matches_generated` | 1000000 |
| `max_position_conversions` | 200 |
| `max_line_table_bytes` | 536870912 (512 MiB) |

页硬上限 `limit<=200`；HTTP 序列化响应硬上限 `2097152` bytes（2 MiB），
超限 typed `413 response_too_large`，不返回部分 200。错误/取消/deadline
绝不交付 partial 200；serialization 后仍执行最终 deadline gate，失败 typed
`504 search_deadline_exceeded`。

## 错误映射

全部沿用闭集 `error.schema.json` envelope `{error,code,retryable}`（除
admission `503 busy` 外 `retryable=false`）：

| HTTP | code | 触发 |
|---:|---|---|
| 400 | `bad_request` | raw query 未知/重复/malformed/UTF-8；缺失/空 pin；limit 越界/畸形；不支持 query shape、空/超长字面 |
| 400 | `invalid_cursor` | malformed/空/超长/checksum 错/结构或位置非法（含非 UTF-8 字符边界） |
| 400 | `unsupported_cursor_version` | `lsfN`, N != 1 |
| 400 | `non_advancing_cursor` | valid-checksum cursor 未严格前进 |
| 409 | `snapshot_mismatch` | 请求 pin 或 cursor pin 不等于 loaded snapshot |
| 409 | `cursor_query_mismatch` | 同 pin cursor 的 literal/pattern kind 不匹配 |
| 409 | `cursor_case_mismatch` | 同 pin cursor 的 case 标志不匹配 |
| 413 | `response_too_large` | 序列化成功页超过 2097152 bytes |
| 500 | `internal` | 脱敏内部/content/storage/serialization 失败（不含 SQL/源/路径/库原文） |
| 503 | `busy` | 共享 admission 排队超时（retryable=true + Retry-After） |
| 504 | `search_deadline_exceeded` | 共享执行期限在 planner/扫描/页提交/渲染/序列化 gate 过期 |

## Capabilities 与契约文件

- `GET /api/v1/capabilities` #315 曾将默认固定 inventory 升为 36/34/76；当前
  #319 后为 **37 endpoints / 35 features / 76 limits**（3 条可选 mount 路由全注册时最多
  **40/38/76**）：#315 的 `endpoints` 增加 `/api/v1/search/literal`；固定 features 增加
  `literal_fulltext_cursor=true`；新增始终存在的闭集 detail 对象
  `literal_fulltext_cursor` 公开 endpoint、`http_only_opt_in=true`、
  `retained_router_supported=false`、limit/literal/cursor/response 上限、固定
  budget 七项、`budgets_caller_adjustable=false`、outcomes、cursor_binding 与
  limitation。**不新增顶层 `limits` key**（保持 76），避免调用方误以为预算可调。
- `docs/api/schemas/search-literal-response.schema.json`：闭集响应 schema；
  `docs/api/schemas/error.schema.json` 增加 `cursor_case_mismatch` 与
  `non_advancing_cursor`；`docs/api/schemas/capabilities-response.schema.json`
  更新 endpoints enum/count、feature、detail 与可选路由 allOf 计数；
  `docs/api/openapi-v1.yaml` 增加 path（GET + HEAD 405）、参数/错误码/说明；
  `tools/test_api_v1_schema.py` 增加 `search_literal` schema registry、
  `check_search_literal_data_semantics` 独立跨字段 checker、正反 contract
  tests 与真实 `xref serve` TCP schema 测试。JSON Schema 本身无法表达
  `hits.len()<=limit`、token 绑定/前进、global_no_match/outcome/work 跨字段
  耦合与字节长度，由 checker/测试强制。
- 旧 `/api/v1/search`（8 字段 offset/500/10000 cap）、`/api/v1/search/ast`
  与既有 capabilities 字段/行为保持兼容；新入口仅显式请求该路径时使用。

## 测试与公开脱敏证据

Rust 真实 TCP 测试：
`crates/xref-server/tests/search_literal.rs`（2 passed）使用匿名临时真实 Git
A/B 仓库（fixture commit A `d7b7538e884b8e0c9803c0e1ab990e55d0416701`、B
`c2411d964838ea0727c860255257316a6608b47a`），包含单文件 >1200 命中
（`a_dense/dense.txt` 1,250 行 `dense_needle`，其 `needle` 命中 2,500）、全局
`needle` >10,000（A/B `needle` oracle，10 个 bulk 文件各 1,000 行）、
`c_sparse` 空/单命中、`d_boundary`/`e_boundary` 跨文件边界各 10 命中、
Unicode Kelvin `U+212A`/长 s `U+017F`/emoji/CJK/CRLF/NFC 与 NFD 对照/跨行
phrase/重叠 `aaaa` 非重叠 0、4/长行 >200 snippet highlight、字面 `+`/`%`/
空格、B 后 dirty live worktree 不泄漏；oracle 为独立 raw `git show` blob +
无 cap regex/snippet 计算，HTTP 响应逐页与 #314 库响应全字段相等。覆盖：
limit 1/7/200 代表遍历、默认 limit 100、重复/改 query/pattern kind/case/pin/
version/checksum/position/non-advancing/非 UTF-8 边界 cursor、空首屏 vs 空
continuation 尾页、raw 未知参数/预算提升/重复/malformed/非法 UTF-8 400、
错 pin/padded/CURRENT 409、缺失/空 pin 优先级、HEAD/POST 405 与 Allow GET、
`Duration::ZERO` 504（含空候选与 pin/query/cursor 优先级）、旧 `/search`
500/10000 cap 与旧 `/search/ast` 闭集 shape 回归、capabilities 字段与无
CURRENT/索引写副作用；另有 `crates/xref-server/src/lib.rs` 单测验证 synthetic
zero-hit budget 终止映射、2 MiB 响应上限 413、以及 adapter 渲染前与
serialization 后 deadline gate。`tools/test_api_v1_schema.py` 的
`SearchLiteralSchemaContractTest`（正反闭集/语义/OpenAPI/error schema）与
`SearchLiteralHttpSchemaTest`（真实 `xref serve` loopback TCP 响应与
capabilities schema）覆盖契约。

一次本地 debug 构建的公开脱敏 work counters 证据（`dense_needle`，limit=7，
共 179 页；fixture 为匿名合成数据，不含本机路径/账户/机器配置；wall/RSS 不是
响应字段，也未在此宣称 Android17 性能）：

| page | candidate_planner_runs | candidate_files | candidate_metadata_files | candidate_metadata_bytes | content_read_bytes | line_table_builds | line_table_bytes | regex_evaluated_bytes | matches_generated | position_conversions | entries_returned | recomputed_previous_page_hits |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1 | 5 | 1 | 17 | 37500 | 1 | 37500 | 37500 | 8 | 7 | 7 | 0 |
| 10 | 1 | 5 | 1 | 17 | 37500 | 1 | 37500 | 35611 | 8 | 7 | 7 | 0 |
| 100 | 1 | 5 | 1 | 17 | 37500 | 1 | 37500 | 16711 | 8 | 7 | 7 | 0 |

解释：每页重建 planner 与 dense 文件 line table（`line_table_bytes=37500`、
`content_read_bytes=37500` 如实计量，不声称消除重建）；evaluator 从 cursor
byte offset 开始，因此深页 `regex_evaluated_bytes` 不增反降（16711 <= 37500）；
每页只产生 `limit+1=8` 个匹配（含 lookahead）、7 次 position/snippet 转换与
返回、0 次前页命中重算；HTTP adapter 不重读源码/不重算坐标，只序列化库页。

复现命令：

```sh
cargo fmt --all -- --check
cargo clippy --locked -p xref-server --tests -- -D warnings
cargo test --locked -p xref-server --test search_literal -- --nocapture
cargo test --locked -p xref-server --lib literal_search_
python -m unittest tools.test_api_v1_schema.SearchLiteralSchemaContractTest -v
# 构建 release xref 后（CI 已构建）运行真实 xref serve TCP schema 测试：
python -m unittest tools.test_api_v1_schema.SearchLiteralHttpSchemaTest -v
```

## MCP sibling（#316 `openxref_search_literal`）

`xref mcp` 新增第 28 个只读本地工具 `openxref_search_literal`，薄映射本路由；
不修改 HTTP/库/索引/普通 CLI/Web/context/retained/mount/其它 grammar 或旧 27
工具的顺序/输入/响应，只新增一项。工具闭集 schema：
`required=["snapshot_id","q"]`、`additionalProperties=false`、可选 omitted-only
strict integer `limit` 1..=200（schema default 100；省略不传由 HTTP 默认决定，
never clamped）、可选 omitted-only raw string `cursor`（schema 只声明 string，
无 minLength/maxLength）。结构/类型错误（missing/null/bool/float/unknown/
`offset`/`mount`/`scope_evidence`/`kind`/`literal`/`budget`/URL/extra）本地 typed
400 且零 GET；合法 string `q`/`cursor`（含空、regex/多 pattern/filter/超长、
malformed/unsupported-version/wrong-pin/query/kind/case/tampered/非前进/超长
cursor）原样转发一次并编码一次，由 HTTP 返回 typed 400/409，不在本地预解析、
trim、NFC/NFD 归一化、大小写折叠、二次 percent decode、重写、本地 cap 或
cursor 校验/重算中篡改。本地优先级明确为 closed schema → required 非空
snapshot_id → strict limit → cursor 类型；本地非法（含 wrong pin + invalid
limit）零 GET，而结构合法请求保留 HTTP pin 优先级。显式 pin 不自动选
CURRENT；每个可接受调用恰一 GET（参数顺序 snapshot_id,q,optional limit,
optional cursor，各编码一次），无 capability preflight/retry/自动续页/
fallback/隐式 pin 或第二 GET。

200 闭集 14 字段 #315 response 直接作为 `structuredContent`/`response`（无
wrapper，text JSON 相等），validator 仅在 200 后 fail-closed 校验：pin 绑定
（200 wrong pin → typed 409 `snapshot_mismatch` + re-pin hint）、effective limit
（省略响应 100）、`continuation` 等于请求是否带 cursor、续页成功时非空
`next_cursor` 必须与本次输入 cursor 字节不同（重复返回输入 cursor 视为未前进
成功，typed internal；输入仍 opaque 不解析，合法同请求重放仍允许）、通过共享 legacy
`parse_query` 绑定 `literal`/`pattern_kind`/`case_sensitive`（不另造 evaluator、
不提前取代 backend typed errors）、closed 9-field hits 的 UTF-8 path 顺序/
非重叠半开 byte range/坐标边界/UTF-16 snippet highlight（同时保留 1-based
byte `col` 与 0-based half-open UTF-16 highlight 的区别）、fixed coordinates、
outcome/next_cursor/continuable/global_no_match/budget_exhausted_reason/closed
23-field work 与固定 #314 counters/预算；不据 opaque cursor 宣称授权、内容匹配
或全局完整性。空 continuation exhausted 不冒充全局 no-match；零命中
`budget_exhausted` terminal 且不得循环重试；partial budget 保留 cursor；旧
server 404 或 legacy 200 shape 不降级成功；backend typed 400/409/413/503/504
原样透传并带 `_meta.http_status`/retryability；无第二次 GET。工具 annotations
为 `readOnlyHint=true/destructiveHint=false/idempotentHint=true/openWorldHint=false`
（stateless replay-stable cursor，非单次消费分页）。测试覆盖在
`crates/xref-cli/tests/mcp_search_literal_serve.rs`：真实匿名 Git A/B + local TCP
+ stdio、单文件 >1200 命中、全局 >10000 遍历逐页 raw HTTP 对拍与 raw Git
oracle、Unicode Kelvin/长 s/emoji/CJK/CRLF、字面 `+`/`%`/NFC/NFD、dirty/A/B
隔离、真实 cursor 续页/重放/错误绑定、空首屏/空 continuation 尾页、本地
零 GET/一次 GET/typed pass-through、old 404/legacy 200、synthetic budget
partial/zero-hit（明确非真实超限）与 40+ response-binding negative matrix；
官方 SDK 1.27.0 `tools/verify_mcp_sdk_interop.py` 新增 discovery/schema/真实
stdio 调用/直连 HTTP 对拍/续页/错 pin 检查（28 tools、128 checks、A=154/B=145
proxy requests）；相关历史 report verifier 保留 27-tool 档位并接受当前
28-tool clean binary。

## Web sibling（#317 显式 `Literal (paged)` 模式）

Web 新增显式独立搜索模式 `Literal (paged)`（`mode=literal-paged`，deep link
别名 `mode=literal` 规范化到同一模式，不静默回落 Full），仅在
`features.literal_fulltext_cursor=true`、endpoints 含本路由且顶层闭集 detail
完整匹配时启用；旧服务/未知/畸形/错误能力显式 unavailable 且零本路由/旧
search GET，无 fallback。首屏一次 GET（仅 `snapshot_id,q,limit` 其中 limit
1..200），仅显式手动 Next page 原样带服务端 opaque `next_cursor` 一次；无
自动续页/重试/换 pin/offset 回退，cursor 不进 URL/history/DOM。selected/
pending/unresolved Full mount 意图阻止并零 GET，须显式清除/取消后才全快照
检索；Literal URL 恢复携带 `mount`（含空值）也在发请求前建立 pending/
unresolved scope 并先显示 mount block，切回 Full 仍恢复未清除 scope；URL/
历史恢复缺少或空 `snapshot_id` 显示显式 pin prompt 且零请求，Enter/刷新/
Back/Forward 不可自动绑定 loaded/CURRENT，只有用户显式选择 loaded snapshot
后才写入 exact pin 并发一次首屏（手动从正常欢迎页新建查询不受影响）。200
响应由纯 `web/src/literalPagedSearch.ts` fail-closed 校验闭集 14/9/
8/23 字段、pin/limit/continuation、cursor 形状/前进/输入回显/循环、命中顺序/
范围/UTF-16 highlight、固定 coordinates、global_no_match/空续页尾/budget
partial/zero-hit、固定 work/budget；有界页替换只保留当前页，Q 输入/limit/
模式/pin/scope 变化立即失效旧 session 与延迟响应。详见
`docs/web-literal-paged-search.md`。

限制：HTTP 本身仅 normal loaded-snapshot 只读 opt-in；不接受调用方预算/offset/
mount/AST/其它查询语法；不接 retained、CLI、context；#316 MCP 与 #317 Web
仅作上述薄客户端，不提供 Android17 性能或跨部署 SLO 声明。
