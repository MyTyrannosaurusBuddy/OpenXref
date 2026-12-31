# Opt-in retained 固定代目录树 HTTP 适配（#206 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有八条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`）之外挂载既有目录树 `GET /api/v1/tree`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；tree/files/
  symbols 无搜索期限）。
- `retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一九条路由，显式配置 search 执行期 deadline（用于对照/零 deadline 注入）；
  tree 行为不受该 deadline 影响。

既有十个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198 +blame、
#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline、#203
+files 默认/显式 deadline）保持原路径集不变（`tree` 仍 404），默认/显式
search deadline 语义兼容；不修改默认 `serve()`、`AppState`、默认 Router、
CLI/MCP/Web、OpenAPI/公开 schema、索引格式、热管理/GC/自动激活；不挂载
`/api/v1/tree/descendants`、目录历史、`tree/prefix` 或任何新树特殊路由。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `ApiQuery<V1Tree>`、`ApiQuery` 错误 envelope、
  `v1_tree_in`、`tree_entry_json`、`Searcher::tree`/`tree_page`、不可变
  `PathDirectoryIndex` 与既有 `tree1:` cursor codec；未重写 tree SQL/排序/
  cursor/目录优先规则/错误优先级。
- **无 pin 兼容**：`snapshot_id` 未出现时选择
  `RequestGenerationSelector::Default`，在 admission 前捕获当前内存 default
  pool ownership；单代/切换 default 后同代 payload、status、Content-Type、
  Content-Length 与默认单代 HTTP 逐字节一致。retained service 未初始化
  default 时，无 pin tree 返回 typed 503 `busy`（`retryable=true`，
  `Retry-After: 1`，继承 #200），不冷加载、不读 `CURRENT`、不回落驻留代；
  显式 pin 仍可工作。
- **严格 pin**：`snapshot_id` 出现时按一次解码后的原样字节作为
  `Pinned(raw)`（不 trim），只选择已驻留固定代；空/空白/非法/未知/非驻留/
  `CURRENT`/穿越路径均返回 409 `snapshot_mismatch`（不进入 admission、不
  cold-load、不回落默认、不读 `CURRENT`）。引号 pin 校验先于已解析 query 的
  depth/limit/cursor 语义校验，保留默认 `v1_tree_in` 的 error precedence；
  缺失/非法/重复 known 参数等提取期错误仍为 400。
- **Legacy 形态**（无 `limit` 且无 `cursor`）：成功闭集为 `snapshot_id` +
  `entries`（无 `complete`/`next_cursor`）。`depth` 缺省 1、有效值 clamp
  `1..=3`（`0`/`1`→1，`2`→2，`3`/`99`→3）；`path` 缺省 root，所有前缀按
  `trim_matches('/')` 处理（`/`、`""`、`/a/`、`a` 同义；不存在/文件路径前缀
  返回空 `entries` 200）。返回条目目录优先（按完整路径排序），随后文件按完整
  路径排序；目录项 `lang`/`size`/`mtime` 为 `null`，文件项来自索引捕获的
  `FileMeta`（`lang` 字符串、`size` 字节、`mtime` 捕获毫秒）；depth 递归只
  展开到有效深度（depth 3 会列出第 3 层目录但不下钻其中文件）。深度收敛与
  目录/文件顺序完全由既有 `PathDirectoryIndex::query` 决定。
- **显式分页形态**（提供 `limit` 或 `cursor`）：必须有显式 `limit`
  `1..=500`（缺省/0/>500 不 clamp，400 `bad_request`）；仅有效 `depth=1`
  支持分页（`depth=2/3/99` 或 `depth` 缺省但有效非1 的组合返回 400；
  `depth=0` clamp 为1可配分页）；`path` 同样 trim `/` 后作为规范目录。
  `cursor` 必须显式带 `limit`；`tree1:` cursor 解码校验版本 `v==1`、
  `snapshot_id` 非空且 ≤4096、`dir` ≤4096 且不含 NUL、`after_kind` 仅
  `dir`/`file`、`after_path` 非空且 ≤4096 且不含 NUL、非空 `dir` 时
  `after_path` 必须位于该目录下（`dir/...`）；畸形/未知版本/越界边界均
  400。cursor 绑定 snapshot + 规范目录：同一 generation 的 `/a/` 与 `a`
  通用，跨目录（`ab`/`/`/`a/sub`）400，跨 generation（cursor snapshot 与
  已加载 snapshot 不同）typed 409 `snapshot_mismatch`。响应闭集为
  `snapshot_id` + `entries` + `complete` + `next_cursor`；每页条目 ≤limit，
  目录优先并按既有 `query_page` 的 boundary 比较给出剩余；`complete=true`
  时 `next_cursor=null`，不完整页非空且 `next_cursor` 为 `tree1:` 字符串。
  分页仅读当前固定 snapshot 的不可变目录索引，不保存历史 session/状态。
- **捕获元数据与只读证明范围**：`entries` 只描述当前索引 snapshot 中已索引
  文件的路径结构（不枚举 `.git`/未跟踪/实际 worktree 额外文件），文件
  `size` 与对应 Git blob 字节长度一致，`mtime` 是索引捕获时 SQLite 存值
  （毫秒）而非当前 stat 或 Git commit time；选中 entry 的 `path` + 同一固定
  `snapshot_id` 的 `GET /api/v1/file` 必须读到该代捕获的 Git blob 内容。

## 准入、ownership 与只读

- 选择发生在 admission 之前：`PreparedRequest` 在进入 #188 bounded admission
  前固定 selected generation pool ownership，覆盖排队、checkout、树查询、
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
- `GET /api/v1/tree` 注册为 axum `get()`，HEAD 走默认 GET-only fallback
  （同 status/Content-Type/Content-Length、空 body），POST/PUT/DELETE/PATCH/
  OPTIONS 为 405；未挂载路径（旧构造器 tree、任何构造器的 descendants/
  health）404。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺失/畸形/重复 query、非法 depth/limit、cursor 缺 limit/畸形/未知版本/跨目录 | 400 | `bad_request` | 有效 pin 下与默认单代 HTTP 同 status/code/message/字节 |
| 显式 pin 空/非法/未知/非驻留/CURRENT/穿越 | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异） |
| cursor 绑定 snapshot 与已加载 snapshot 不同（pin 或 default） | 409 | `snapshot_mismatch` | 来自既有 `v1_tree_in` cursor 校验，无 fallback |
| 无空闲连接、队列满/超时、未初始化 default | 503 | `busy` | `retryable=true` + `retry-after: 1`；no-idle 503 vs 默认 500 继承 #191 |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；tree 不受 search execution
deadline 影响，`..._with_deadline(ZERO)` 仅使同一路由集的
`GET /api/v1/search` 返回 typed 504 `search_deadline_exceeded`，
tree/files/symbols 仍正常 200。

## 真实测试与范围

`crates/xref-server/tests/retained_http_tree.rs`（4 项，真实 Git A/B/C +
dirty/untracked 尾部、独立 SQLite `files` rows + `git ls-tree -r -l` raw
blob size 对拍、默认单代 HTTP 同代逐字节 parity、real TCP、确定性 admission/
checkout/body gate、zero-linger RST、CURRENT tombstone 与 index/Git 指纹）：

- **固定代/oracle/legacy+分页/路由/chain**：A/B/C 已索引路径结构覆盖根目录、
  嵌套、同前缀异目录（`a` vs `ab`）、Unicode/中文空格目录、同 path 内容不同、
  A/B/C 增删文件、dirty/untracked 不泄漏；每代独立验证 tracked blob size、
  固定 `mtime`（A `1111111111000ms` vs B/C `1222222222000ms`，build 后 live
  改 `1333333333000ms` 不重 stat）、根/前缀 legacy depth 缺省/1/2/3/0/99
  clamp 与目录优先排序；显式分页覆盖 limit K=1/2/3/500 多页拼接与末页
  （`src/many` 5/4 文件、`src/dup` 单文件、`src/wide` 503 direct children
  含 3 目录+500 文件：K=500 跨目录/文件边界两页、K=2 共 252 页、末页
  complete/next_cursor 校验）；逐页与独立 SQLite oracle 和默认同 pin HTTP
  逐字节 parity；原始 `tree1:` cursor 畸形/未知版本/超长/含 NUL/越界目录/
  空路径/跨目录 400 与合法手造 boundary 正控；未知 query 忽略字节一致；
  pin 空/非法/加空白/非驻留/未知/CURRENT/穿越 409 零 admission/零 cold-load，
  提取期 400 先于 pin；旧 10 构造器 tree 404、新构造器保留八旧路由且
  descendants/health 404；C 释放 A 后加载、A→B→C default 切换、A/B/C
  legacy/分页全量 parity、跨代 cursor/pin 409、跨目录 400、pinned A 续页拼接
  无重漏且与 B default 页面隔离；tree entry 选中 path+同 pin `GET file`
  读回各自 Git blob（脏工作树内容不被服务）；HEAD fallback/405；索引/Git
  指纹不变。
- **deadline/构造器兼容/no-default**：新默认构造器 tree/search/files/
  symbols parity；`_with_deadline(ZERO)` search 504、tree/files/symbols 200、
  slot/permit/checkout 回收、search_cancelled=0；旧 search/search_symbols/
  files 构造器 tree 404 且各自 search/files/symbols 兼容；tree 错误矩阵有效
  pin 字节 parity、坏 pin precedence 零 admission；无 default 503 busy
  Retry-After 1 零 admission/cold-load，显式 pin tree 200。
- **admission/checkout/queued RST/timeout**：单 worker holder 占满时无 pin
  default A tree 请求排队并在 admission 前捕获 A，default 切 B 后释放仍
  返回 A，新无 pin 返回 B；queue saturated 503 busy Retry-After 1 零额外
  execution；A external checkout 占唯一连接时 pinned A 503 no-idle 不抢占
  而 B 可读、释放恢复；真实 TCP zero-linger queued RST 清理 waiter 且
  executions_started 不增；短 queue_timeout 150ms 真实 503 busy
  Retry-After 1、queue_timeouts=1、零额外 execution，释放后 B 可读。
- **body gate/HEAD/direct drop/RST**：首帧 gate 挂起时 worker 空闲、default
  A→B 可切、B 可读、A `PoolStillReferenced`、C CapacityExceeded；HEAD 200 同
  content-length 空 body 且仍由 held GET 持有 A；drain 字节一致、A release、
  C load/read oracle；direct Router 未 poll Response drop 后才释放 A；
  zero-linger RST 命中 gate 后释放 A/允许 C；全程 history active/pending=0、
  只读指纹不变。
- 未声称生产热切换/部署/自动 GC/descendants/目录历史或全路由支持；既有
  default serve/AppState/CLI/MCP/Web/OpenAPI/schema/索引格式未改。
