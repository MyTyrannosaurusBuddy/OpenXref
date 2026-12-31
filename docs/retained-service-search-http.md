# Opt-in retained 固定代全文搜索 HTTP 适配（#200 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器：

- `retained_file_xref_history_refs_blame_search_router(Arc<RetainedService>)`：
  在既有五条 retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
  `GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
  `GET /api/v1/file/blame`）之外挂载既有全文
  `GET /api/v1/search`（复用默认搜索语义）。
- `retained_file_xref_history_refs_blame_search_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一路由集，允许调用方显式配置执行期 deadline（用于对照测试或注入
  `Duration::ZERO`）；deadline 不从 HTTP 请求暴露，不改变旧构造器/options
  必填字段或默认路由。

既有四个构造器（`retained_file_xref_router`、
`retained_file_xref_history_router`、`retained_file_xref_history_refs_router`、
`retained_file_xref_history_refs_blame_router`）保持原路径集不变（`search`
仍 404）。不修改默认 `serve()`、`AppState`、默认 Router、CLI/MCP/Web、
OpenAPI/公开 schema、索引格式、h2c 组合或自动激活；不新增管理接口、
历史 session、搜索取消标志或部署行为。

## 选择、固定代与语义复用

- 薄 adapter 复用既有 `ApiQuery<V1Search>`、`ApiQuery` 抽取错误 envelope、
  `v1_search_in_with_deadline_and_cancel(..., cancel=None)` 与
  `full_search_json_with_deadline_and_cancel`；未重实现查询 parser、
  candidate planner、limit/offset clamp、命中收集、UTF-16/byte 坐标、
  `complete`/`truncated`/`next_offset` 或错误优先级。
- **无 pin 兼容**：`snapshot_id` 未出现时选择
  `RequestGenerationSelector::Default`，在 admission 前捕获当前内存 default
  pool ownership；默认搜索与 retained 单代/切换 default 后同代 payload、
  status、Content-Type、Content-Length 与字节完全一致。retained service 未
  初始化 default 时，无 pin 搜索返回 typed 503 `busy`（`retryable=true`，
  `Retry-After: 1`，继承 retained 约定），不读取 `CURRENT`、不 cold-load、
  不回落到驻留代；显式 pin 仍可工作。
- **严格 pin**：`snapshot_id` 出现时把一次解码后的非空/原样字节作为
  `Pinned(raw)`（不 trim），只选择已驻留固定代；空/空白/非法/未知/非驻留/
  `CURRENT`/穿越路径均为 409 `snapshot_mismatch`，不 cold-load、不回落默认、
  不读 `CURRENT`、不进入 admission。成功响应/错误 envelope 与默认单代搜索
  同 status/code；pin 拒绝时 message 使用 retained service 格式（与默认
  loaded-snapshot message 有兼容差异）。默认单快照搜索自身也不 trim pin，
  因此 padded pin 在两边均为 409 `snapshot_mismatch`。
- **查询保持默认语义**：`q` 必填；未知额外参数（包括 `future`、`path`、
  `root`、`repo`、`commit`、预算/`deadline_ms` 等）继续按默认行为忽略，不
  引入路径/root 探测或固定 index 越界；缺失/非法/重复 known 参数、负数/
  溢出 numeric、空 q、filter-only、`sym:`、不支持的 regex 等返回既有 400
  `bad_request`，字节/消息与默认单代 HTTP 对齐；`limit` 默认 100 并 clamp
  到 `1..=200`，`offset` 合法 `0..=10000`（超过 400 `bad_request`，不静默
  clamp）；offset 无状态，不保存 cursor/session。`mount` 为 #273 显式可选
  selector：无 `mount` 请求保持上述字节/行为不变；显式 `mount` 走同一
  `V1Search`/`v1_search_in_with_deadline_and_cancel` 与 shared HTTP search
  core，要求显式非空 exact `snapshot_id`（缺失/空 400；错 pin/非驻留 pin
  409 `snapshot_mismatch` 先于 mount 语义）、scoped 请求严格 once-decoded
  mount/pin 去重与 percent/UTF-8 校验（400），并按 `docs/api-v1.md` §3 映射
  invalid/malformed 400、unknown/not-selected 404，catalog unavailability/
  unsupported 409 固定安全错误；固定驻留代 A/B 各自在自己的捕获内容内按
  selector 查询，保留读者/lease/队列 ownership、HEAD fallback 与 cancel
  语义，不新增响应字段或跨代 fallback。
- **固定 pin 分页示例**：显式 pin 续页必须每页带同一 `snapshot_id`（URL
  encoded），例如 `GET /api/v1/search?q=needle&snapshot_id=<genA>&limit=100&offset=100`，
  下一 state 读取 `next_offset`（不可跨 default 切换后无 pin 续 A 页）。
  无 pin 每页只代表该次请求当下捕获的 default，不承诺跨请求一致性。
- 成功响应复用 `owned_json_response`（16 KiB 分块 streaming + 既有
  `Content-Length`），字段/顺序/字节与默认搜索同代 HTTP 逐字节一致；
  `GET /api/v1/search` 注册为 axum `get()`，HEAD 走默认 GET-only fallback
  （同 status/Content-Type/Content-Length、空 body），POST/PUT/DELETE/PATCH/
  OPTIONS 为 405；只在显式构造器挂载，未挂载路径 404。

## 执行 deadline、准入与取消边界

- 默认构造器使用既有 `DEFAULT_SEARCH_EXECUTION_DEADLINE_MS = 5000` 的
  cooperative worker 执行期限：从 worker 实际开始执行起算，与 admission
  `queue_timeout`（排队等待）和 HTTP 总延迟分离。期限在候选规划后（含空
  候选路径）、每个候选文件开始前、每次 regex match 迭代之间、返回前检查；
  耗尽返回 typed **504 `search_deadline_exceeded`**，`retryable=false`，
  **无 `Retry-After`**，不返回 partial hits；启动的 worker 结束并归还
  pool checkout/lease/permit，后续 B 搜索可读。
- `..._with_deadline(service, Duration::ZERO)` 为确定性零期限对照：每次
  搜索在工作器内 checkpoints 立即返回 typed 504，同时保留 `check_snapshot`
  与 limit/offset/regex 结构验证的优先级（非法 pin 仍 409、非法 query/offset
  仍 400）。请求参数不能覆盖/暴露预算。
- **取消边界保持 #179/#182**：adapter 固定传 `cancel=None`，不把 handler
  future 任意 drop 当作运行中搜索取消，不伪造 HTTP/1 cancel，也不新增 h2c
  或搜索取消计数器；正常/错误/504 搜索不递增 `search_cancelled_*`。客户端
  在 queued 阶段（admission 前）真实 TCP RST 会清理 waiter 并计入
  `queue_cancelled_total`，不启动 blocking work/executions；queued 请求超过
  `queue_timeout` 返回 503 `busy`（`Retry-After: 1`），不启动 execution。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：
  queue saturated/timeout/无空闲连接/无 default → 503 `busy`
  `retryable=true` + `retry-after: 1`（no-idle 503 vs 默认 AppState 500 继承
  #191 opt-in 差异）；`PreparedRequest` 在选择时固定 pool ownership，覆盖
  排队、checkout、执行、序列化与 HTTP body 生命周期；default 切换不改变已
  排队请求捕获的代。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、HEAD（GET fallback 后 body 剥离）、直接 Router 未 poll Response
  drop、真实 TCP zero-linger RST 均只在 body/guard drop 时释放；A body 持有
  时 B 可读、A 不能 release（`PoolStillReferenced`）、C 容量拒绝；drain/
  RST/drop 后释放、A 可 release、C 可 `pin_generation`/读取。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments；
  Git fixture 工作树/`.git`/对象库指纹保持不变；不创建 history session
  （`history_stats` active/pending=0）。

## HTTP 路由与 typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺失/非法/重复 query、空 q、offset>10000、unsupported regex/filter-only | 400 | `bad_request` | 与默认单代 HTTP 同 status/code/message/字节 |
| 文件内容缺失等既有搜索读取错误 | 404 | `not_found` | 沿用既有 library/API 映射 |
| 显式 pin 空/非法/未知/非驻留/CURRENT/穿越 | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异） |
| 执行期 cooperative deadline 耗尽 | 504 | `search_deadline_exceeded` | `retryable=false`，无 `Retry-After`，worker/slot/lease 回收 |
| 无空闲连接、队列满/超时、未初始化 default | 503 | `busy` | `retryable=true` + `retry-after: 1`；no-idle 503 vs 默认 500 继承 #191 |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；HEAD 使用 GET fallback
（成功与错误均非 405）且不挂载路径 404。

## 真实测试与范围

`crates/xref-server/tests/retained_http_search.rs`（4 项，真实 Git A/B/C
`A→B→C` 与 dirty/untracked 尾部、raw `git show <commit>:<path>` 独立字节/
UTF-16/高亮 oracle、默认单代 HTTP 同代逐字节 parity、real TCP、确定性
admission/checkout/body gate、zero-linger RST、CURRENT tombstone 与
index/Git 指纹）：

- **固定代/oracle/分页/路由**：A/B 两驻留代在 `--snapshot`/内存 default 下
  CJK/emoji/CRLF literal、regex、正反 path filter、no-hit、`limit` clamp
  1..=200、`offset=10000` 合法空尾页、5 行/3 行分页 `next_offset`/`complete`/
  `truncated` 末页、501 行单文件 500 匹配 cap 的 dense 截断（100 hits/
  `truncated=true`/`complete=false`/`next_offset=null`）逐字段与 raw Git
  oracle 对拍并与默认 HTTP 逐字节一致；default 从 A 切 B 后 pinned A 续页与
  B 无 pin 续页不同；未知/非法/非驻留 pin 409 零 admission/零 cold-load；
  CURRENT tombstone 全程不读不写；dirty/untracked/C marker 不可见；旧四个
  构造器 search 404、新构造器保留五条旧路由且挂 search；HEAD GET fallback
  成功/错误、其他方法 405、未挂载 404；未知/恶意参数（含 deadline 预算名）
  忽略且同字节；query 错误与 limit/offset 行为 parity；索引/Git 指纹不变。
- **deadline/错误/no-default**：默认构造器 5s 正常搜索同默认单代 parity；
  `..._with_deadline(ZERO)` 真实 typed 504 `search_deadline_exceeded`（无
  Retry-After、真实错误 envelope 字节、started/finished/errored=1、
  active/in_flight/executing=0、available permit 归还、pool checkout 归还、
  search_cancelled=0），正常构造器 B/A 后续可读；空候选路径也 504；坏 pin
  409 零 admission；坏 regex/offset 400 先于 deadline；无 default 服务的
  无 pin 503 busy Retry-After 1 且零 admission/cold-load，显式 pin 正常。
- **admission/checkout/queued RST/queue timeout**：单 worker holder 占满时
  无 pin 默认 A 请求真实 TCP 排队并在 admission 前捕获 A；default 切 B 后
  释放仍返回 A；新无 pin 请求 B；队列饱和 503 busy Retry-After 1 零额外
  execution；A 外部 checkout 占唯一连接时 pinned A 503 busy 不抢占而 B
  可读、释放恢复；真实 TCP zero-linger queued RST 清理 waiter
  (`queue_cancelled_total+1`) 且 `executions_started` 不增；短 queue_timeout
  真实 503 busy + Retry-After 1 且 queue_timeout 计数/零额外 execution；
  holder 释放后 B 可读。
- **body gate/HEAD/direct drop/RST**：中间件挂起首帧后 worker 已空闲
  （in_flight/executing/active=0），default A→B 可切且 B 可读，A 仍
  `PoolStillReferenced`、C 容量满；HEAD 200 同 content-length 空 body 且
  只释放自身 guard；gate drain 后响应字节与普通响应对拍、A 可 release、C
  可 load/读；直接 Router 未 poll Response 持有 A 到 drop 后才可 release；
  zero-linger RST 命中 body gate 后释放 A 并允许 C load/读；全程无 history
  session、CURRENT/index/Git 指纹不变。
- **未在 retained fixture 中伪造的控制**：真实运行中 HTTP/1 FIN/RST 不臂
  取消（`cancel=None` 保持 #179/#182 真实传输限制）由既有 #179/#182 测试与
  `search_deadline.rs` 覆盖；h2c 组合/新取消语义、默认 serve/AppState/
  CLI/MCP/Web/OpenAPI/schema/索引格式未改，不宣称生产热切换或全路由支持。
