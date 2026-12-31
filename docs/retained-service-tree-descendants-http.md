# Opt-in retained 固定代递归后代目录 Top-K HTTP 适配（#216 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有十三条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`）之外挂载既有固定快照递归后代目录 Top-K
`GET /api/v1/tree/descendants`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；tree descendants
  与 xref spans/file symbols/include/files/symbols/tree/relationships 无搜索期限）。
- `..._tree_descendants_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十四条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；tree descendants 行为不受该 deadline 影响。

既有二十个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198
+blame、#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline、
#203 +files 默认/显式 deadline、#206 +tree 默认/显式 deadline、#208 +include
默认/显式 deadline、#210 +file_symbols 默认/显式 deadline、#212 +xref_spans
默认/显式 deadline、#214 +relationships 默认/显式 deadline）保持原路径集
不变（`tree/descendants` 仍 404），默认/显式 search deadline 语义兼容；不修改
默认 `serve()`、`AppState`、默认 Router、`/api/v1/context` 接入、CLI/MCP/Web、
`#215` OpenAPI/`tree-descendants-response.schema.json`/文档、索引格式、目录
索引/排序/限额、关系路由语义、热管理/GC/自动激活，也不新增任何其它路由。
新 retained constructor 是显式嵌入 opt-in，不改变 standalone 默认 disabled
flag 或 `--tree-descendants` loopback-only 启动政策。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `V1TreeDescendants`、`ApiQuery`、`RawQuery`、
  `validate_tree_descendants_query_parameters`、`v1_tree_descendants_in`、
  `Searcher::directory_descendant_top_k` 与显式 `HEAD` 405 handler；无第二套
  目录查询、canonicalization、排序、K+1 逻辑、预处理/扫描或 work 计数。
- **raw pin（与 relationships 不同，不 trim）**：启用 route 的
  `snapshot_id` 必须原始解码后非空；缺失/空 -> typed 400 `bad_request`
  （固定 message 同默认 enabled handler），在任何 admission/default capture
  之前返回；任意非空值（包括纯空白、前后空白包裹、`CURRENT`/未知/其他代/
  穿越 pin）按字节原样 `Pinned` 选择，未驻留即 typed 409
  `snapshot_mismatch`，绝不 trim/回落 default/CURRENT/冷加载/读工作树。相邻
  `GET /api/v1/relationships` 的既有 trim/required pin 契约不变（前后空白
  包裹的驻留 A pin 仍 trim 后选中 A）。
- **优先级**：严格 raw query 白名单与一次解码（只允许 `snapshot_id`/
  `directory`/`limit`；未知/编码 key、重复 decoded key 含编码变体、畸形
  percent、非法/截断 UTF-8）typed 400 先于 pin；缺失/空 pin 400 先于
  admission；有效非空错/未驻留 pin 409 先于 limit/directory 校验；正确 raw
  pin 后 `limit` 省略 20、严格 ASCII 十进制 `1..=100` 不 clamp（前导零合法；
  空/符号/小数/非数字/0/101/溢出/重复 400），`directory` 一次解码后按
  `clean_rel_path` canonicalize（省略/空 root，`/`/`.`/`..`/反斜杠/重复
  分隔符别名，raw UTF-8 字节 <=4096 在 canonicalize 前校验，NUL/逃根 400）；
  library `InvalidLimit`/`InvalidDirectory` 400、`SnapshotMismatch` 409 原样
  映射。pin 正确且同代时，200 payload 与启用默认 HTTP server 的
  `GET /api/v1/tree/descendants` 逐字节一致；同代 whitelist/缺失空 pin/
  invalid limit/directory 错误 payload 亦逐字节一致。非驻留 pin 使用 retained
  service 现有 typed 409 `snapshot_mismatch` envelope（status/code 相同，无
  default/冷加载/回落）。
- **成功响应**：原样透出闭集六字段 `{snapshot_id,directory,limit,entries,
  truncated,work}`；`entries` 仅 `{path}` 真实目录后代（不含自身/文件/相邻
  兄弟前缀），按 UTF-8 字节严格升序，K+1 lookahead 决定 `truncated`，无总数/
  续页；`work` 原样透出 `sorted_directory_paths_prefix_binary_search` 与
  `binary_search_probes`/`sequential_paths_checked`/`paths_accessed`/
  `entries_returned` 实际查询期计数。真实 loadable 非 canonical SQLite
  metadata 目录 key 按生产实际证据原样返回，不额外修 schema 或重写 metadata。

## 准入、ownership 与 HEAD

- 选择发生在 admission 之前：raw non-empty pinned selector 在
  `PreparedRequest` 进入 #188 bounded admission 前固定 selected generation
  pool ownership；覆盖排队、checkout、库查询、序列化与 HTTP body 生命周期；
  default A→B 切换不改变已排队/已捕获的 A 请求，旧 A held response 期间 B
  可独立调度/读取。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接 -> 503 `busy` `retryable=true` +
  `retry-after: 1`；客户端 queued 阶段真实 TCP zero-linger RST 清理 waiter
  计入 `queue_cancelled_total` 且不启动 blocking work；排队超过
  `queue_timeout` 返回 503 `busy` 且不增加 execution。relationships 的既有
  排队/超时行为不变。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、直接 Router 未 poll Response drop、真实 TCP zero-linger RST 均只在
  body/guard drop 时释放；A body 持有时 B 可读、A 不能 `release_resident`
  （`PoolStillReferenced`）、C `pin_generation` 容量拒绝；drain/RST/drop 后
  释放、A 可 release、C 可加载。HEAD 显式 405 + `Allow: GET` + 空 body，
  不提取 query、不查询目录索引、不启动 admission/worker/lease，不改变
  capacity 或已有 ownership 状态；POST/PUT/DELETE/PATCH/OPTIONS 为 405。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments，
  不重建/新增目录索引；Git fixture 工作树/`.git`/对象库指纹保持不变；不创建
  history session。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 白名单/畸形 percent/非法 UTF-8/重复 decoded key/未知参数 | 400 | `bad_request` | 在 disabled/pin 之前；同默认 enabled |
| 缺失/空 `snapshot_id` | 400 | `bad_request` | 在 admission/default capture 之前，固定 message |
| 非空空白/trim-wrapper/错/未知/未驻留/`CURRENT`/穿越 pin | 409 | `snapshot_mismatch` | raw 不 trim；先于 limit/directory；不冷加载/回落 |
| 正确 raw pin 后非法 `limit`/`directory` | 400 | `bad_request` | 库 query 前映射同默认 enabled |
| 成功（含 root/leaf/missing/file path、K/K+1、alias、loadable 非 canonical） | 200 | — | 与默认 enabled 同代 payload 逐字节 parity |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

standalone 默认 disabled 行为保持：旧/默认 Router 未显式开启时
`GET /api/v1/tree/descendants` 仍返回 typed 409 `tree_descendant_unavailable`，
显式 `--tree-descendants` 仍要求 loopback bind 且启动早于 pool/router；新
retained constructor 不改变该政策。旧 `/api/v1/tree` depth/page、include/
file symbols/xref spans/relationships 等旧路由语义不变。

## 真实测试与范围

`crates/xref-server/tests/retained_http_tree_descendants.rs`（5 项）：

- **固定 Git A/B/C + 独立 oracle/路由/parity/pin**：真实 Git A/B/C 目录变化
  （删除/新增/移动，dirty/live/未跟踪不入索引，CURRENT 临时 tombstone 仍
  固定）+ 独立 raw `git ls-tree -r --name-only -z` 文件路径祖先目录展开
  （排除文件与查询自身）、UTF-8 字节排序、精确下界二分探测 + 顺序路径检查
  计数 oracle 对拍全部响应字段；覆盖 root/alias、leaf/missing/file path、
  `a/b` 与 `a/bc`/`a/b2`/`a/b!x` 兄弟前缀、同名 `common` 不同父目录、deep、
  真实 20/100/101 宽目录 K=1/20/100 恰好 K/超过 K/边界计数、end-of-list seq0
  vs nonmatching boundary seq1、Unicode NFC/NFD/中文/空格/combining、字面
  `+`/`%2F` 和相邻路径 raw URL 一次解码/双编码负控、ASCII/Unicode 4096/4097
  UTF-8 字节（4096 alias canonical a/b 成功、+1 字节 400）、全部 alias、
  前导零 limit、同代默认 enabled HTTP 200 与错误（whitelist/缺失空 pin/
  invalid limit/directory）逐字节 parity；raw pin no-trim、缺失/空 400、
  纯空白/padded/错/未知/CURRENT/穿越/非驻留 409 先于 invalid limit/directory、
  extraction 400 优先、无 default capture/冷加载/执行；default A→B 后 raw
  padded A pin 409 而 relationships 仍 trim 选 A（200），A/B 精确 pin 仍与
  默认启用 server parity；显式 HEAD 405/Allow GET/空 body 在有效/畸形/
  缺失/错 pin/4097 目录下零 extraction/query/lease/admission 且 GET 后不变；
  旧二十构造器 descendants 404、新十四路由挂载且 context/health 仍 404；
  standalone disabled 仍 typed409/HEAD 405；旧 `/api/v1/tree` 等旧路由保持；
  CURRENT/index 主文件/repo 指纹不变、history sessions=0。
- **deadline/构造器兼容/no-default**：默认与显式 deadline 构造器
  descendants/其他无 deadline 路由（files/symbols/tree/include/file_symbols/
  xref_spans/relationships）正常 200 且与默认启用 HTTP parity；
  `_with_deadline(ZERO)` search 仍 typed 504 `search_deadline_exceeded` 且
  slot/permit/checkout 回收、descendants 仍 200；旧 search/relationships
  deadline 构造器 descendants 404；无 default service 仅驻留 A：缺失/空 pin
  400（零 admission/execution/load），纯空白与 padded A pin 409，显式 A
  pin 200 同代 parity，未知 pin 409 零 load，history=0。
- **admission/queue/timeout/RST**：真实 TCP 单 worker 阻塞；A pinned 请求
  排队后 default A→B 切换、A 不可 release（PoolStillReferenced），释放
  worker 后排队请求仍返回 A oracle；saturation 503 busy/retry-after 1、
  checkout 占用时 A 503 no-idle 且 B 可读、释放恢复；真实 TCP zero-linger
  排队 RST 清理 waiter 零额外 execution；150ms queue_timeout 503 busy
  `queue_timeouts=1`、零额外 execution、B 正常；history=0、只读指纹不变。
- **body gate/HEAD/direct drop/RST ownership**：确定性 middleware gate 卡住
  首帧（不依赖大 payload/socket buffer）；gate 时 admission idle，default
  A→B 后 B 可读、A release PoolStillReferenced、C pin CapacityExceeded；
  HEAD 405 不增 execution/queue；drain 后字节一致并释放 A、加载 C 读取；
  直接 Router 未 poll Response drop 释放 A、C 可读；zero-linger RST 命中
  gate 释放 A、C 可读；history pending/active=0、只读指纹不变。
- **loadable 非 canonical metadata**：真实 Git+SQLite 将 `files.path`/
  `path_key` 改为重复分隔符/反斜杠/`.`/`..`/`%2F`/CRLF 目录 key；retained 与
  默认 enabled 同代查询逐字节 parity 且与独立模拟目录 key/排序/二分/顺扫
  oracle 一致，所有怪 key 原样返回、查询 canonical directory 不回写
  metadata、存储行/CURRENT/index/repo 指纹不变。
- 未声称生产热切换/部署/自动 GC/其他新路由或新关系/目录语义；既有默认
  serve/context/CLI/MCP/Web/OpenAPI/#215 schema/索引格式未改；既有
  #120/#123 Rust/CLI 测试保持；范围仅显式 opt-in retained descendants
  GET adapter。
