# Opt-in retained 固定代 include/import 解析 HTTP 适配（#208 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有九条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`）之外挂载既有 include/import 解析
`GET /api/v1/include`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；include/files/
  symbols/tree 无搜索期限）。
- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十条路由，显式配置 search 执行期 deadline（用于对照/零 deadline 注入）；
  include 行为不受该 deadline 影响。

既有十二个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198
+blame、#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline、
#203 +files 默认/显式 deadline、#206 +tree 默认/显式 deadline）保持原路径集
不变（`include` 仍 404），默认/显式 search deadline 语义兼容；不修改默认
`serve()`、`AppState`、默认 Router、CLI/MCP/Web、OpenAPI/公开 schema、索引
格式、热管理/GC/自动激活，也不新增任何路由。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `V1Include`、`ApiQuery`、`v1_include_in` 与
  `xref_index::resolver::resolve_include_paths`（内部既有 `IncludePathIndex`、
  `dotted_import_candidates`、basename/suffix/relative 规则）；无第二套解析器、
  SQL 或证据语义。
- **无 pin 兼容**：`snapshot_id` 未出现时选择
  `RequestGenerationSelector::Default`，在 admission 前捕获当前内存 default
  pool ownership；单代/切换 default 后同代 payload、status、Content-Type、
  Content-Length 与默认单代 HTTP 逐字节一致。retained service 未初始化
  default 时，无 pin include 返回 typed 503 `busy`（`retryable=true`，
  `Retry-After: 1`，继承 #200），不冷加载、不读 `CURRENT`、不回落驻留代；
  显式 pin 仍可工作。
- **严格 pin**：`snapshot_id` 出现时按一次解码后的原样字节作为
  `Pinned(raw)`（不 trim），只选择已驻留固定代；空/空白/非法/未知/非驻留/
  `CURRENT`/穿越路径均返回 409 `snapshot_mismatch`（不进入 admission、不
  cold-load、不回落默认、不读 `CURRENT`）。pin 校验先于 `origin` 拒绝和源
  `path` 404；缺失/非法/重复 known query 参数等提取期 400 仍先于 handler pin。
- **请求/返回保持默认语义**：`path`、`target` 必填；`line?` 为 0-based
  `u32`（handler 使用 `saturating_add(1)` 查 SQLite `includes` 1-based line；
  `line=u32::MAX` 不溢出，按无 occurrence 返回既有 200 unresolved+reason），
  `quoted?` 默认 false，`snapshot_id` 精确字节校验，`origin` 出现即 400
  （包括空值 `origin=`；include 合并所有 evidence，不能静默忽略）。
  未给 `line` 是既有 heuristic target lookup（不声称已验证 occurrence）；给
  `line` 需要 SQLite `includes` 行完全匹配 `file_id + line + target + quoted`，
  不匹配返回既有 200 `unresolved`、`reason: "no indexed include occurrence at
  this line"`、`targets: []`、`truncated: false`。源 `path` 缺失 404
  `not_found`。目标路径是索引路径而非 live filesystem；`target` 中
  backslash→slash 的既有 resolver 归一化保持。
- **成功闭集**：`snapshot_id,path,line,target,truncated,status,targets`
  （invalid occurrence 另有 `reason`）；`line` 保留请求的 0-based 值或 null；
  `targets[]` 为 `{path,line:0,character:0}`（target 坐标恒 0/0）；空 →
  `unresolved`，1 且非截断 → `resolved`，其它 → `ambiguous`；
  `truncated=true` 也保持 `ambiguous`。候选集按路径 UTF-8 字节序 sort/dedup；
  `MAX_INCLUDE_CANDIDATES=64` 仅在真实候选数 >64 时截断并置
  `truncated=true`（64 项不截断）。
- **候选语义**：保留既有 qualified suffix（`<mach/port.h>` 只匹配完整
  `/mach/port.h` 后缀，不降级为无关 basename）、quoted/relative `../`/`./`、
  精确路径、basename、dotted Java/Kotlin（`.java`/`.kt` 包路径后缀）行为；
  Java/Kotlin dotted import 先于通用路径/basename，资源文件/错包同名类不会
  抢占。成功响应复用 `owned_json_response`（分块 streaming +
  `Content-Length`），同代字节与默认 HTTP 一致。
- **捕获边界**：include occurrence 与候选路径来自当前固定 snapshot 的 SQLite
  `includes`/`files` 行及 resolver；不读取工作树 dirty/untracked 或 live
  worktree 额外文件；pinned `GET /api/v1/file` 同 pin 可读回源/目标 Git blob
  捕获内容。不同 generation 的同名路径/候选集不串，跨代 pin 必 409。

## 准入、ownership 与只读

- 选择发生在 admission 之前：`PreparedRequest` 在进入 #188 bounded admission
  前固定 selected generation pool ownership，覆盖排队、checkout、include 查询、
  序列化与 HTTP body 生命周期；default 切换不改变已入队请求。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接/无 default → 503 `busy` `retryable=true` +
  `retry-after: 1`（no-idle 503 vs 默认 AppState 500 继承 #191 opt-in
  差异）。客户端在 queued 阶段真实 TCP zero-linger RST 清理 waiter 计入
  `queue_cancelled_total` 且不启动 blocking work；排队超过 `queue_timeout`
  返回 503 `busy` 且不增加 execution。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、HEAD（默认 GET fallback 后 body 剥离）、直接 Router 未 poll
  Response drop、真实 TCP zero-linger RST 均只在 body/guard drop 时释放；
  A body 持有时 B 可读、A 不能 release（`PoolStillReferenced`）、C 容量拒绝；
  drain/RST/drop 后释放、A 可 release、C 可 `pin_generation`/读取。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments；
  Git fixture 工作树/`.git`/对象库指纹保持不变；不创建 history session。
- `GET /api/v1/include` 注册为 axum `get()`，HEAD 走默认 GET-only fallback
  （同 status/Content-Type/Content-Length、空 body），POST/PUT/DELETE/PATCH/
  OPTIONS 为 405；未挂载路径（旧构造器 include、任何构造器 descendants/
  health）404。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺失/畸形/重复 query、`origin` 出现（含空） | 400 | `bad_request` | 有效 pin 下与默认单代 HTTP 同 status/code/message/字节 |
| 显式 pin 空/非法/未知/非驻留/CURRENT/穿越 | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异）；priority 先于 origin/path |
| 源 `path` 不在固定 snapshot | 404 | `not_found` | 不读 live filesystem |
| invalid occurrence（line/quoted/target 不匹配） | 200 | — | 既有健康 `unresolved` + fixed reason，不是 HTTP 错误 |
| 无空闲连接、队列满/超时、未初始化 default | 503 | `busy` | `retryable=true` + `retry-after: 1`；no-idle 503 vs 默认 500 继承 #191 |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；include 不受 search
execution deadline 影响，`..._with_deadline(ZERO)` 仅使同一路由集的
`GET /api/v1/search` 返回 typed 504 `search_deadline_exceeded`，
include/files/symbols/tree 仍正常 200。

## 真实测试与范围

`crates/xref-server/tests/retained_http_include.rs`（4 项，真实 Git A/B/C
source/header + Java/Kotlin fixture、SQLite `includes`/`files` rows 与 raw
Git blob source/line/target/quoted oracle、默认单代 HTTP 逐字节 parity、
real TCP、确定性 admission/checkout/body gate、zero-linger RST、CURRENT
tombstone 与 index/Git 指纹）：

- **固定代/oracle/路由/chain**：A/B/C source/header 变化（`src/use.c`
  include 行与 target/quoted/line 改变、A-only/B-only/C-only 候选增删、同
  basename/目录限定/javadotted/Kotlin），SQLite include rows 与 raw Git blob
  源码行逐一核对；A/B/C 固定 pin（显式 `--snapshot gen_a` 同时 CURRENT=B，
  默认 B/C）include 响应与独立 resolver/SQLite oracle 和默认同 pin HTTP
  逐字节 parity；resolved/ambiguous/unresolved/invalid occurrence（错 line/
  quoted/target、`line=u32::MAX`、heuristic 省略 line 不验证 occurrence）与
  既有 200 reason 边界；quoted 相对、`../`/`./`、qualified suffix 不降级
  basename、`dir\win.h` backslash→slash、Case 保留、target/q.h 目录后缀
  多候选、Java/Kotlin dotted import 资源名不抢占/多候选 ambiguous、Kotlin
  line validation 无 occurrence；真实 65/64/70 候选截断 64/不截断与 §
  `MAX_INCLUDE_CANDIDATES=64` 对照；unknown query 字节一致；错误/pin
  precedence/零 admission/零 cold-load、CURRENT tombstone；同 pin GET file
  读取源与目标 raw Git blob，live dirty worktree 不泄漏；HEAD fallback/405；
  索引/Git 指纹不变。
- **deadline/构造器兼容/no-default**：新默认构造器 include/search/files/
  symbols/tree parity；`_with_deadline(ZERO)` search 504、include/files/
  symbols/tree 200、slot/permit/checkout 回收、search_cancelled=0；旧 12 构造器
  include 404（旧 search/symbols/files/tree 默认/显式 deadline 兼容）；错误
  矩阵/坏 pin precedence 零 admission；无 default 503 busy Retry-After 1 零
  admission/cold-load，显式 pin include 200。
- **admission/checkout/queued RST/timeout**：default A include 请求排队并在
  admission 前捕获 A，default 切 B 后释放仍返回 A（与 B 新 no-pin payload
  不同），新 no-pin 返回 B；queue saturated 503 busy；A external checkout
  no-idle 503 不抢占而 B 可读、释放恢复；真实 TCP zero-linger queued RST
  清理 waiter 零额外 execution；短 queue_timeout 150ms 真实 503 busy
  Retry-After1、queue_timeouts=1、零额外 execution。
- **body gate/HEAD/direct drop/RST**：首帧 gate 挂起 worker 空闲、default
  A→B 可切、B 可读、A PoolStillReferenced、C CapacityExceeded；HEAD 200 同
  content-length 空 body 且仍持有 A；drain 字节一致持久 A、释放 A/加载 C；
  direct Router 未 poll Response drop 释放 A；zero-linger RST 命中 gate 释放
  A/允许 C；history active/pending=0、只读指纹不变。
- 未声称生产热切换/部署/自动 GC/其它新路由；既有 default serve/AppState/
  CLI/MCP/Web/OpenAPI/schema/索引格式未改；未发现既有 include 解析生产缺陷
  需另立反例。
