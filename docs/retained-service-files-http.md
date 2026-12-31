# Opt-in retained 固定代文件路径发现 HTTP 适配（#203 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有七条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`）
之外挂载既有路径发现 `GET /api/v1/files`：

- `retained_file_xref_history_refs_blame_search_symbols_files_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；files/symbols 无搜索期限）。
- `retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一八条路由，显式配置 search 执行期 deadline（用于对照/零 deadline 注入）；
  files 行为不受该 deadline 影响。

既有八个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198 +blame、
#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline）保持原路径集
不变（`files` 仍 404），默认/显式 search deadline 语义兼容；不修改默认
`serve()`、`AppState`、默认 Router、CLI/MCP/Web、OpenAPI/公开 schema、索引
格式、热切换管理、GC、自动激活或 `files/prefix`、`files/basename` 等特殊
路由；不新增 glob/正则/精确路径查询、目录递归、tree/outline/context。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `ApiQuery<V1Files>`、`ApiQuery` 错误 envelope、
  `v1_files_in` 与 `Store::search_files`：
  `SELECT path,lang,size,mtime FROM files WHERE path LIKE ?1 ESCAPE '\' ORDER BY path LIMIT ?2`；
  未重写 SQL、路径匹配、排序、分页或错误优先级。
- 请求 `path` 必填，是已索引 `files.path` 的 escaped SQLite literal
  `LIKE '%path%'` 子串查询（`%`/`_`/反斜线按字面匹配；保留 SQLite LIKE 的
  ASCII 大小写不敏感行为，不宣称全 Unicode case fold），不是任意文件系统
  路径读取；空字符串 `path=` 按既有行为合法并匹配全部已索引文件。
- **无 pin 兼容**：`snapshot_id` 未出现时选择
  `RequestGenerationSelector::Default`，在 admission 前捕获当前内存 default
  pool ownership；单代/切换 default 后同代 payload、status、Content-Type、
  Content-Length 与默认单代 HTTP 逐字节一致。retained service 未初始化
  default 时，无 pin files 返回 typed 503 `busy`（`retryable=true`，
  `Retry-After: 1`，继承 #200），不冷加载、不读 `CURRENT`、不回落驻留代；
  显式 pin 仍可工作。
- **严格 pin**：`snapshot_id` 出现时按一次解码后的原样字节作为
  `Pinned(raw)`（不 trim），只选择已驻留固定代；空/空白/非法/未知/非驻留/
  `CURRENT`/穿越路径均返回 409 `snapshot_mismatch`（不进入 admission、不
  cold-load、不回落默认、不读 `CURRENT`）。pin 校验先于 `offset>10000`/
  limit 等已解析 query 边界校验，保留默认 `v1_files_in` 的 error precedence。
- **查询与返回**（`docs/api-v1.md` §8）：`limit` 默认 100，clamp `1..=500`；
  `offset` 无状态 `0..=10000`，超过 400 `bad_request`，不静默 clamp；未知
  普通 query 参数按默认行为忽略（含 `future`/`root`/`repo`/`commit`/
  `deadline_ms` 等）；缺失/非法/重复 known 参数返回 400 `bad_request`，
  status/code/message/字节与默认 HTTP 对齐。成功响应闭集：
  `snapshot_id`、`files[]`（`path`、`lang`、`size`、`mtime`）、`next_offset`、
  `complete`；`size` 与已索引原始 blob 字节数一致，`mtime` 是捕获期存储的
  SQLite `files.mtime` 值（不是当前 stat 或 Git 历史时间）。success 复用
  `owned_json_response`（16 KiB 分块 streaming + `Content-Length`）。
- **分页**：`next_offset` 仅在 `has_more && returned > 0 &&
  offset + returned <= 10000` 时输出数值；`complete=!has_more` 独立计算。
  `complete=false,next_offset=null` 在 offset 硬上限（10000）后仍有候选时是
  合法非空结果，不能套用 `complete == (next_offset != null)` 的错误不变量；
  `complete=true ⇒ next_offset=null`；数值 `next_offset` 必为非空 incomplete
  页且 `next_offset >= returned`（offset 非负）；空 `files:[]` 必为
  `complete=true,next_offset=null`。固定 A 的 path discovery → `GET /file`
  或 `GET /xref` 必须携带同一 A pin；无 pin 不承诺跨 default 切换一致性。
- 路径发现结果为当前固定 snapshot 的已索引文件元数据；`path`/`lang` 是
  SQLite 中 opaque loader 字符串，symbol_id/path 等身份仅在同 snapshot/pin
  内使用；不读取工作树 dirty/untracked 文件或磁盘 `CURRENT`。

## 准入、ownership 与只读

- 选择发生在 admission 之前：`PreparedRequest` 在进入 #188 bounded admission
  前固定 selected generation pool ownership，覆盖排队、checkout、SQLite
  files 查询、序列化与 HTTP body 生命周期；default 切换不改变已入队请求。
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
- `GET /api/v1/files` 注册为 axum `get()`，HEAD 走默认 GET-only fallback
  （同 status/Content-Type/Content-Length、空 body），POST/PUT/DELETE/PATCH/
  OPTIONS 为 405；只在显式构造器挂载，未挂载路径 404。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺失/畸形/重复 query、offset>10000 | 400 | `bad_request` | 与默认单代 HTTP 同 status/code/message/字节 |
| 显式 pin 空/非法/未知/非驻留/CURRENT/穿越 | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异） |
| 无空闲连接、队列满/超时、未初始化 default | 503 | `busy` | `retryable=true` + `retry-after: 1`；no-idle 503 vs 默认 500 继承 #191 |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；`files` 本身不受 search
execution deadline 影响，`..._with_deadline(ZERO)` 仅使同一路由集的
`GET /api/v1/search` 返回 typed 504 `search_deadline_exceeded`，files/symbols
仍正常 200。

## 真实测试与范围

`crates/xref-server/tests/retained_http_files.rs`（5 项，真实 Git A/B/C
+ dirty/untracked 尾部、独立 SQLite `files` rows `path/lang/size/mtime` +
raw `git show <commit>:<path>` blob size oracle、默认单代 HTTP 同代逐字节
parity、real TCP、确定性 admission/checkout/body gate、zero-linger RST、
CURRENT tombstone 与 index/Git 指纹）：

- **固定代/oracle/分页/路由/chain**：A/B 已索引文件清单不同（A-only 删除、
  B-only/C-only 新增、同 basename 异目录 `src/dup/target.c` 与
  `src/other/target.c`、`src/dir a|b/中文 空格+100%.txt`、literal `%`/`_`
  及邻近合法文件 `lit%one` vs `litXone`、`under_score` vs `underXscore`、
  ASCII case `CaseMix`、空文件、5/4 个 `many/file_*` 分页文件）；逐项与
  SQLite rows + raw Git blob size oracle 对拍并同默认 HTTP 逐字节 parity；
  空 path、no-hit、limit 默认/0→1、offset=10000 空尾页、错误参数同默认字节、
  未知/恶意参数忽略、pin 空/非法/平铺/non-resident/穿越 409 零 admission/
  零 cold-load、pin precedence、旧 8 构造器 files 404、新构造器保留七旧
  路由；CURRENT tombstone、dirty/untracked/C marker 不泄漏；fixed A path
  discovery→pinned A file/xref 内容与 raw Git blob 对拍、default A→B 后
  pinned A 续页/内容隔离 vs B 无 pin 页面、A-only 文件在 B pin 下 404 无
  fallback、B 同 path 内容不同；HEAD fallback/405/404、索引/Git 指纹不变。
- **deadline/构造器兼容/no-default**：新默认构造器 files/search parity；
  `_with_deadline(ZERO)` search 504、files/symbols 200、slot/permit/checkout/
  lease 回收、search_cancelled=0；旧 search/search_symbols 构造器 files 404
  且各自 symbols/search 兼容；坏 pin precedence 零 admission；无 default
  503 busy Retry-After 1 零 admission/cold-load，显式 pin 200。
- **admission/checkout/queued RST/timeout**：单 worker holder 占满时无 pin
  default A files 请求排队并在 admission 前捕获 A，default 切 B 后释放仍
  返回 A，新无 pin 返回 B；queue saturated 503 busy Retry-After 1 零额外
  execution；A external checkout 占唯一连接时 pinned A 503 no-idle 不抢占
  而 B 可读、释放恢复；真实 TCP zero-linger queued RST 清理 waiter 且
  executions_started 不增；短 queue_timeout 150ms 真实 503 busy
  Retry-After 1、queue_timeouts=1、零额外 execution，释放后 B 可读。
- **body gate/HEAD/direct drop/RST**：首帧 gate 挂起时 worker 空闲
  （in_flight/executing=0、available_permits=1）、default A→B 可切、B
  可读、A `PoolStillReferenced`、C CapacityExceeded；HEAD 200 同
  content-length 空 body 且仍由 held GET 持有 A；drain 字节一致、A release、
  C load/read oracle；direct Router 未 poll Response drop 后才释放 A；
  zero-linger RST 命中 gate 后释放 A/允许 C；全程 history active/pending=0、
  只读指纹不变。
- **真实 10002 文件硬 cap fixture**：10002 个真实 Git/索引文件
  `src/many/f_00000..09999.txt`；SQLite 10002 rows 与 raw Git blob size
  对拍、默认 limit100/limit999→500、offset0/2/4 小页无重复/漏项、
  offset9998/limit2→next_offset=10000、offset=10000/limit1→非空
  `complete=false,next_offset=null`（仍有候选）、offset9998/limit4→末尾4项
  `complete=true,next_offset=null`、offset=10001→400；CURRENT/index 指纹
  不变。
- 未声称生产热切换、部署、自动 GC、特殊 files 路由、tree/outline/context
  或全路由支持；既有 default serve/AppState/CLI/MCP/Web/OpenAPI/schema/
  索引格式未改。
