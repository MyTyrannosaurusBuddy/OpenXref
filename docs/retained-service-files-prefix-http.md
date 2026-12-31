# Opt-in retained 固定代路径前缀 keyset HTTP 适配（#219 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有十五条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`、`GET /api/v1/tree/descendants`、
`GET /api/v1/file/find`）之外挂载既有固定快照 raw 路径前缀 keyset 续页
`GET /api/v1/files/prefix`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；files prefix 与
  其余无 deadline 路由不受该 deadline 影响）。
- `..._file_find_files_prefix_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十六条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；files prefix 无搜索期限。

既有二十四个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198
+blame、#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline、
#203 +files 默认/显式 deadline、#206 +tree 默认/显式 deadline、#208 +include
默认/显式 deadline、#210 +file_symbols 默认/显式 deadline、#212 +xref_spans
默认/显式 deadline、#214 +relationships 默认/显式 deadline、#216
+tree/descendants 默认/显式 deadline、#218 +file/find 默认/显式 deadline）
保持原路径集不变（`files/prefix` 仍 404），默认/显式 search deadline 语义兼容；
不修改默认 `serve()`、`AppState`、默认 Router、`/api/v1/context` 接入、
CLI/MCP/Web、OpenAPI/公开 schema、索引格式、搜索 deadline、管理/GC/部署、
`v1_files_prefix_in`/`PathDirectoryIndex`/`FilePrefixCursor` 语义，也不新增
其他路由或跨文件/regex/搜索期限/预算 override/cursor 重写/GC/自动加载。
新 retained constructor 是显式嵌入 opt-in，不改变 standalone 默认 serve/
CLI/MCP/Web 政策。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `V1FilesPrefix`、`ApiQuery`、`v1_files_prefix_in`、
  `PathDirectoryIndex`、`FilePrefixCursor`（`FILE_PREFIX_CURSOR_VERSION=1`、
  32 KiB hex JSON 上限）、`Searcher::file_path_prefix_page` 与
  `owned_json_response`；无第二套 cursor 编码/解码、SQL、路径排序、keyset
  seek 或 work 计数。retained service 侧 `files_prefix_json` 在 admission 前
  捕获固定 generation pool ownership，单次 `execute_prepared` 执行，
  `RetainedResponse` ownership guard 沿响应 body stream 完整生命周期。
- **Query 保留既有 `V1FilesPrefix` 契约**：`prefix: String` 实际必填
  （缺失 400；显式空串 `prefix=` 匹配全部路径，按已有 #74 行为不改），
  原始大小写敏感 `starts_with` 字节前缀、`<=4096` UTF-8 bytes；不 trim、
  不做 Unicode 归一化、glob/regex 或二次 decode。`limit?` 默认 20、严格
  `1..=100` 不 clamp（前导零合法；0/101 等 400）。`cursor?` 可选旧 v1
  hex JSON。`snapshot_id?` 可选：
  - **None** 沿用 `Default` selector，在 admission 前固定 service 当前默认
    代；绝不根据 cursor 隐式换代或冷加载；无 default 时直接失败（retained
    service 既有 typed 503 `busy`），不偷偷选驻留代。
  - **Some(raw)** 按原始字节字面 `Pinned` 选择，**不 trim**：空字符串、
    纯空白、前后空白包裹/padded、`CURRENT`、穿越/未知/非驻留 pin 均不匹配
    -> typed 409 `snapshot_mismatch`，绝不回落 default/CURRENT/冷加载。
- **优先级**：`ApiQuery<V1FilesPrefix>` 提取（缺/重复/类型错误/畸形编码等）
  先于 selector；非驻留显式 pin 在 admission 前 409（零 admission/queue/
  execution/load）；仅当 selector 解析到驻留代（或有效 Default）后才在共享
  `v1_files_prefix_in` 内检查 prefix/limit/cursor。未知 query 参数按既有
  `V1FilesPrefix`/`ApiQuery` 行为忽略（不引入 #217/#218 严格白名单）；重复
  known 参数/提取错误保持既有 400。
- **Cursor 与续页**：旧 cursor 十六进制 JSON `{v:1,snapshot_id,prefix,
  last_path}` 最多 32 KiB；`snapshot_id`/`prefix`/`last_path` 必须原样，坏/
  空/奇数 hex、未知字段、缺字段、空 snapshot/空 last_path、`last_path` 不以
  cursor.prefix 开头、unsupported v 等 typed 400 `invalid_cursor`/
  `unsupported_cursor_version`；cursor snapshot 与选中代不符 409
  `snapshot_mismatch`（跨代 cursor 不隐式换代/不重启）；同 pin 但 cursor
  prefix 与请求 prefix 不符 409 `cursor_prefix_mismatch`。cursor 是无状态
  keyset（不鉴权上一页、不建立 session），只按 `upper_bound(last_path)` 查找
  `> last_path` 的首路径；同 pin 下合法伪造 `last_path` 按既有 upper_bound
  行为继续。同一 A cursor 在 default A→B 切换后：显式 A pin 仍返回 A 结果；
  不显式 pin（None）捕获 B 后因 cursor snapshot A != B 返回跨代 409。A
  release 后显式 A pin 409 不冷加载；重新显式 `pin_generation(A)` 后原 cursor
  继续正确。与 `/api/v1/files` substring/offset、`/api/v1/tree`、
  `/api/v1/tree/descendants` 语义互不混淆。
- **成功响应**：原样透出闭集 `{snapshot_id,prefix,files,next_cursor,truncated,
  complete,work}`；`files` 每项闭集 `{path,lang,size,mtime}`（来自 immutable
  snapshot 捕获元数据，不是 live worktree 大小/mtime），按完整路径 UTF-8
  字节严格升序，同名不同目录是不同完整路径；`truncated` 只表示后面还有
  下一页（`next_cursor` 非 null / `complete=false`），尾页
  `next_cursor=null`/`truncated=false`/`complete=true`；`work` 原样透出 6
  字段 `{algorithm:"sorted_path_prefix_binary_search",binary_search_probes,
  sequential_paths_checked,paths_accessed,entries_returned,
  metadata_rows_read:0}`，满足 `paths_accessed = probes + sequential`、
  `sequential <= limit+1`、`entries_returned = files.len`；深页以对数二分
  探测 + keyset 续页，不重扫前缀或读取 SQL 元数据行。与同代启用默认 HTTP
  server 的 `GET /api/v1/files/prefix` 成功及正确 pin 业务/query/cursor
  错误 payload 逐字节一致；非驻留/错 pin 使用 retained service 现有 typed
  409 `snapshot_mismatch` envelope（status/code 相同，message 为 service
  兼容差异，无 default/冷加载/回落）。

## 准入、ownership 与 HEAD

- 选择发生在 admission 之前：有效 pinned/Default selector 在 `PreparedRequest`
  进入 #188 bounded admission 前固定 selected generation pool ownership；覆盖
  排队、checkout、查询、序列化与 HTTP body 生命周期；default A→B 切换不改变
  已排队/已捕获的 A 请求；旧 A held response 期间 B 可独立调度/读取。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接 -> 503 `busy` `retryable=true` +
  `retry-after: 1`；提取/非驻留 pin 错误在 admission 前拒绝不排队；驻留
  invalid prefix/limit/cursor 在共享 handler 内校验，真实排队，sole worker
  被占用时持 gate 至 queue timeout 返回 503 `busy`（zero search deadline
  不导致 504），释放 worker 后同一非法输入返回既有 typed 400。客户端 queued
  阶段真实 TCP zero-linger RST 清理 waiter 计入 `queue_cancelled_total` 且不
  启动 blocking work；有效请求 queue timeout 返回 503 `busy` 且不增加
  execution。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、直接 Router 未 poll Response drop、真实 TCP zero-linger RST 均只在
  body/guard drop 时释放；A body 持有时 B 可读、A 不能 `release_resident`
  （`PoolStillReferenced`）、C `pin_generation` 容量拒绝；drain/RST/drop 后
  释放、A 可 release、C 可加载。
- 路由与默认 `/api/v1/files/prefix` 一致注册为 axum `get()`（**默认
  GET-fallback HEAD**）：HEAD 返回同 status/Content-Type/Content-Length、
  空 body，body 剥离后释放自身 ownership（不泄漏 lease/admission slot）；
  POST/PUT/DELETE/PATCH/OPTIONS 为 405。未挂载路径（旧 24 构造器
  `files/prefix`、任何构造器 context/health 等）404。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments，
  不重建/新增 generation；Git fixture 工作树/`.git`/对象库指纹保持不变；
  不创建 history session（active/pending=0）。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 缺 `prefix`、重复 known、类型/畸形提取错误（limit 非数值/负/溢出等） | 400 | `bad_request` | ApiQuery 提取先于 selector；同默认 enabled；未知参数忽略 |
| 缺失/空 `prefix` 之外的长度 >4096 bytes | 400 | `bad_request` | 共享 handler 内；显式空 prefix 合法匹配全路径 |
| 正确驻留/Default pin 后 limit 0/>100 | 400 | `bad_request` | 不 clamp；共享 handler 内；同默认 enabled |
| 显式 `snapshot_id` 空/空白/padded/错/未知/非驻留/`CURRENT`/穿越 | 409 | `snapshot_mismatch` | raw 不 trim；admission 前；零 load/queue/execution |
| 无 default service 的 None selector | 503 | `busy` | retained 既有 NoDefaultGeneration 映射，不偷偷选驻留代 |
| 损坏/空/奇数 hex/未知字段/缺字段/`last_path` 不一致/空 snapshot | 400 | `invalid_cursor` | 旧 v1 cursor 校验；同默认 enabled |
| 不支持的 cursor `v` | 400 | `unsupported_cursor_version` | 旧 cursor 版本校验；不重启 |
| cursor snapshot 与选中代不符（跨代/旧 cursor/新代） | 409 | `snapshot_mismatch` | 不隐式换代/不静默重启 |
| 同 pin 但 cursor prefix 与请求 prefix 不一致 | 409 | `cursor_prefix_mismatch` | 同默认 enabled |
| 成功（含空 prefix、缺失/空结果、K/K+1、深页 cursor、loadable scale） | 200 | — | 闭集响应；与默认同代逐字节 parity |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；retained `query_error_response`
补充传递 `invalid_cursor`/`unsupported_cursor_version`/`cursor_prefix_mismatch`/
`cursor_query_mismatch`（与默认同 status/code/message）。standalone 默认
`GET /api/v1/files/prefix` 行为/预算/响应不变；retained 仅显式 opt-in 嵌入
固定代选择与 ownership harness，不宣称默认 production 热切换或部署。

## 真实测试与范围

`crates/xref-server/tests/retained_http_files_prefix.rs`（6 项）：

- **固定 Git A/B/C + 独立 SQLite/Git tree oracle/路由/parity/query**：真实
  Git A/B/C 固定不同路径集合与内容（B rename `a/old.c`→`a/new.c`、新增/
  删除/嵌套/修改，C 新增/删除/修改；CURRENT C、live dirty/untracked 不污染
  A/B/C）+ 独立 raw `git ls-tree -r --name-only -z <commit>` 路径按 UTF-8
  字节排序 + 独立 SQLite `files(path,lang,size,mtime)` capture 元数据 oracle
  （校验不等同 live worktree 大小）逐字段对拍全部响应与精确 keyset work
  计数（binary search probes/replay sequential/paths_accessed/metadata=0）；
  覆盖 same-name/nested/raw-prefix `a` vs `ab`、Unicode NFC/NFD/中文/空格/
  `+`/literal `%2B`/`%_`/大小写/空/缺失前缀、一次 decode raw URL 与双编码
  负控、K=1/20/100 边界与 K/K+1、空 prefix 全量分页、`src/al` 不匹配
  vendor substring 但 legacy `/api/v1/files` 仍匹配、cursor 逐页无重无漏、
  GET/HEAD 默认 parity/空 body/headers、其他方法 405；同代默认 HTTP 成功及
  缺失/重复/limit/cursor 错误逐字节 parity；旧 24 构造器 `files/prefix` 404、
  新 16 路由挂载且 context/health 404；CURRENT/manifest/主文件/pack/repo
  指纹不变、history=0。
- **pin/Default/cursor/no-default**：有效 cursor 精确编码与同 pin 合法伪造
  last_path 的 upper_bound 续页（无 session/不鉴权上页）；坏/空/奇数 hex/
  超 32KiB/未知字段/缺字段/空 snapshot/空 last_path/不一致 last_path/
  unsupported v 均 typed 400；错 prefix 409 `cursor_prefix_mismatch`；提取
  400 先于 selector，非驻留 pin+非法业务 409 且零 admission/load，resident
  才执行共享业务校验；`snapshot_id` 空/空白/padded/CURRENT/未知 409 no-trim；
  default A→B 后 None 捕获 B + A cursor 跨代 409（同默认 B 字节 parity）、
  显式 A 仍按 A 续页、B 新请求正常；A release 后显式 A 409 不冷加载，重新
  pin A 后原 cursor 继续；无 default service 的 None -> 503 busy 零
  admission/load/不选驻留 A、显式 A 200 parity/oracle、坏 pin 409。
- **deadline/构造器兼容**：默认与显式 deadline files/prefix 200 且逐字节
  parity/oracle；`_with_deadline(ZERO)` 下 files/prefix 与 files/symbols/tree/
  include/file_symbols/xref_spans/relationships/tree_descendants/file_find
  全部 200 parity，search 仍 typed 504 `search_deadline_exceeded` 且
  slot/permit/checkout 回收，files/prefix 仍 200；旧 search/relationships/
  tree_descendants/file_find 零 deadline 构造器/files/prefix 404。
- **admission/queue/timeout/queued RST/no-idle**：真实 TCP 单 worker/单 queue
  slot：提取/selector 错误（缺 prefix/duplicate/坏 limit/非驻留 C pin/空白
  pin）不排队零 execution；驻留 A 坏 limit/超长 prefix/坏 cursor 真实排队后
  释放返回 400/`invalid_cursor` 并与默认同代字节 parity；有效固定 A 请求
  排队后 default A→B 切换仍返回 A oracle、A 不可 release、saturation 503
  busy/retry-after 1；checkout 占用时 A 503 no-idle 且 B 可读、释放恢复；
  真实 TCP zero-linger 排队 RST 清理 waiter 零额外 execution；零 search
  deadline + 150ms queue_timeout 服务中驻留 A 坏 limit 排队至 503 busy
  （非 504），释放后 400，有效请求 queue timeout 503 零额外 execution、B
  正常；history=0、只读指纹不变。
- **body gate/HEAD/direct drop/RST ownership**：确定性 middleware gate 卡住
  首帧；gate 时 admission idle、default A→B 后 B 可读、A release
  PoolStillReferenced、C pin CapacityExceeded；HEAD GET-fallback 返回 200
  同 content-type/content-length/空 body 且只释放自身 ownership（held GET
  仍持 A）；normal drain 字节一致释放 A、加载 C 读取；独立 HEAD C 后
  release C 成功无 ownership 泄漏；直接 Router 未 poll Response drop 释放 A、
  C 可读；zero-linger RST 命中 gate 释放 A、C 可读；history pending/active=0、
  只读指纹不变。
- **真实 HTTP 10k/100k 深页 scale/loadable metadata**：两个真实 loadable
  generation（真实 Git 小仓库种子索引 + SQLite transaction 注入 10k/100k
  `content_length=0` 合法可加载 `files` 元数据行：200 target + N−200
  unrelated + seed）通过真实 retained/default TCP HTTP 分页；独立排序
  oracle/`#74/#60` 同款 keyset/work replay 对拍全部 29 页（early/mid/tail
  与 default 字节 parity、limit=7 无重无漏收集 200 target、尾页 4 条
  complete/尾页 sequential 5/其它页 8、`metadata_rows_read=0`、
  `paths_accessed=probes+seq`、probes <= ceil(log2(F+1))）；校验 10k→100k
  无关路径下早/中/尾页 sequential 不变、probes/paths_accessed 仅对数增长
  （差 <=4），不重扫全部匹配；CURRENT/index/repo 指纹不变、history=0。
- 未声称生产热切换/部署/自动 GC/其他新路由或新 cursor/搜索/排序/元数据
  语义；既有默认 serve/context/CLI/MCP/Web/OpenAPI/schema/索引格式与 #74/
  #60/#203/#206/#216/#218 既有行为未改；范围仅显式 opt-in retained
  `GET /api/v1/files/prefix` adapter。
