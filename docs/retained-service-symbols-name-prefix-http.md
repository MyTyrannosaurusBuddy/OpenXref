# Opt-in retained 固定代符号名前缀 Top-K HTTP 适配（#225 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在 #224 的十八
条 retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`、`GET /api/v1/tree/descendants`、
`GET /api/v1/file/find`、`GET /api/v1/files/prefix`、
`GET /api/v1/files/basename`、`GET /api/v1/files/basename-prefix`）之外，
挂载既有固定快照符号名前缀 Top-K 路由 `GET /api/v1/symbols/name-prefix`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；symbols
  name-prefix 与其余无 deadline 路由不受该 deadline 影响）。
- `..._files_basename_prefix_symbols_name_prefix_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十九条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；symbols name-prefix 无搜索期限。

既有三十构造器（#191 file/xref 至 #224 files/basename-prefix 的各默认/显式
deadline 构造器）保持原路径集不变（`symbols/name-prefix` 仍 404），默认/
显式 search deadline 语义兼容；不修改默认 `serve()`、`AppState`、默认
Router、`/api/v1/context` 接入、CLI/MCP/Web、OpenAPI/公开 schema、索引格式、
搜索 deadline、管理/GC/部署、`validate_symbols_name_prefix_query_parameters`/
`V1SymbolsNamePrefix`/`v1_symbols_name_prefix_in`/
`Searcher::symbol_name_prefix_top_k`/`symbol_name_prefix_api_error` 语义，也不
新增其他符号接口或改变旧路由，不新增生产 CLI/router 选项、CURRENT 热切换、
GC/删除、部署或 MCP/Web 行为。新 retained constructor 是显式嵌入 opt-in，
不改变 standalone 默认 serve/CLI/MCP/Web 政策。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `validate_symbols_name_prefix_query_parameters`、
  `ApiQuery<V1SymbolsNamePrefix>`、`v1_symbols_name_prefix_in`、
  `Searcher::symbol_name_prefix_top_k`、`symbol_name_prefix_api_error` 与
  `owned_json_response`；无第二套查询、排序、过滤、存储或预算。retained
  service 侧 `symbols_name_prefix_json` 在 admission 前捕获固定 generation
  pool ownership，单次 `execute_prepared` 执行，`RetainedResponse` ownership
  guard 沿响应 body stream 完整生命周期。
- **Query 严格三参数白名单**：仅 `snapshot_id`、`prefix`、`limit`；一次 form/
  percent decode，不写回二次 decode；未知 key、重复 decoded key（含 urlencoded
  等价拼写）、畸形 percent-encoding、非法 UTF-8 均先于 selector 400
  `bad_request`。未知参数不忽略。
- **raw pin 必填非空不 trim**：`snapshot_id` 缺失或显式空字符串在 admission
  前 400 `bad_request`，不选择 `Default`、不冷加载、不排队/执行。非空 raw
  pin 按原始字节字面 `Pinned` 选择：纯空白、前后空白/padded、`CURRENT`、
  穿越/未知/非驻留 pin 均不匹配。非驻留 pin 在业务 `limit`/`prefix` 校验
  之前 409 `snapshot_mismatch`，且零 admission/queue/execution/load；绝不
  回落 CURRENT、cold-load 或 live tree。该路由没有 Default 选择器；无
  default 的 service 也要求显式有效 pin。
- **驻留后共享 handler**：`limit` 严格 ASCII 十进制 `1..=100`，缺省 20，
  合法前导零（含极长 5000 个前导零 + 100/101）按数值解析，不 clamp；空、0、
  101、`-1`、`+1`、`%2B1`、小数、非数字、全角数字、溢出、空白等 400
  `bad_request`。`prefix` 是 UTF-8 字面符号名前缀（按 SQLite 字节范围匹配
  符号名，不是路径）：缺失/空、NUL、超过 4096 UTF-8 bytes 拒绝（400）；
  4096 bytes（ASCII 与多字节）合法边界并返回 200 no-hit。大小写、NFC/NFD
  raw byte 拼写、ASCII 单空格/首尾空格/内部空格、Unicode NBSP、`%`/`%2B`/
  `%25`/`_`/`*`/`+` 保持实际库语义，不做 trim/Unicode 归一化/glob/regex
  解释；路径分隔符 `/`、`\` 在符号名前缀中是普通字面字节（合法 200
  no-hit，非路径校验错误）。
- **成功响应闭集**：恰好五个顶层字段 `snapshot_id`、`prefix`、`limit`、
  `entries`、`truncated`；`entries` 每项恰好六个身份字段 `symbol_id`（固定
  snapshot-specific SQLite i64 id）、`name`、`scheme`、`kind`、`lang`、
  `container`（SQL NULL -> JSON null）；不 join location/path，不产生新
  坐标、不丢弃无 location/orphan 身份、不返回 `total`/`cursor`/`complete`/
  `work`/`next_*`。**排序先按 `name` UTF-8 字节升序，再按 `symbol_id` 升序**
  （SQLite `ORDER BY name ASC, id ASC` 范围查询）；同名不同 scheme/kind/
  lang/container 身份永不合并。`truncated` 当且仅当存在第 `K+1` 个匹配身份
  （K+1 lookahead 一行决定，可跨下一个 name bucket）。与同代启用默认 HTTP
  server 的 `GET /api/v1/symbols/name-prefix` 成功及同代业务/query 错误
  payload 逐字节一致；非驻留/错 pin 使用 retained service 既有 typed 409
  `snapshot_mismatch` envelope（status/code 相同，message 为 service 兼容
  差异，无 default/冷加载/回落）。
- **库 typed 错误映射**：`InvalidLimit`/`InvalidPrefix` -> 400
  `bad_request`；`SnapshotMismatch` -> 409 `snapshot_mismatch`；`Storage`
  -> 500 `internal`（sanitized 通用消息，不泄露 SQL/内部路径，不是 400 或
  no-hit）。本适配复用共享 handler 与原 `symbol_name_prefix_api_error`
  映射；测试不伪造不可复现 500 触发，类别映射由既有
  `symbol_name_prefix_error_mapping_splits_400_409_and_sanitized_500` 与共享
  handler 路径保证，retained 测试验证可达 400/409 与默认同代 parity。

## 准入、ownership 与 HEAD

- 选择发生在 admission 之前：有效 pinned selector 在 `PreparedRequest` 进入
  #188 bounded admission 前固定 selected generation pool ownership；覆盖排队、
  checkout、查询、序列化与 HTTP body 生命周期；default A→B 切换不改变已排队/
  已捕获的 A 请求（raw pin 必填，路由不存在隐式 default 请求）；旧 A held
  response 期间 B 可独立调度/读取。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接 -> 503 `busy` `retryable=true` +
  `retry-after: 1`；提取/缺空 pin/非驻留 pin 错误在 admission 前拒绝不排队；
  驻留 invalid limit/prefix 在共享 handler 内校验，真实排队，sole worker
  被占用时持 gate 至 queue timeout 返回 503 `busy`（zero search deadline
  不导致 504），释放 worker 后同一非法输入返回既有 typed 400。客户端 queued
  阶段真实 TCP zero-linger RST 清理 waiter 计入 `queue_cancelled_total` 且不
  启动 blocking work；有效请求 queue timeout 返回 503 `busy` 且不增加
  execution。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、直接 Router 未 poll Response drop、真实 TCP zero-linger RST 均只在
  body/guard drop 时释放；A body 持有时 B 可读、A 不能 `release_resident`
  （`PoolStillReferenced`）、C `pin_generation` 容量拒绝；drain/RST/drop 后
  释放、A 可 release、C 可加载。不创建 history session（active/pending=0），
  不隐式加载 generation。
- 与默认 `/api/v1/symbols/name-prefix` 一致显式 `get(...).head(...)`：HEAD
  返回 **405** `Allow: GET`、空 body，并在路由 handler 直接返回，零
  extraction/query/release/admission/DB 工作；POST/PUT/DELETE/PATCH/OPTIONS
  为 405。未挂载路径（旧 30 构造器 `symbols/name-prefix`、任何构造器
  context/health/file/history 等）404。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments，
  不重建/新增 generation；Git fixture 工作树/`.git`/对象库指纹保持不变。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 未知/重复/畸形 percent/invalid UTF-8 query key/value | 400 | `bad_request` | 白名单校验先于 selector；未知参数不忽略 |
| 缺失/空 `snapshot_id` | 400 | `bad_request` | admission 前；不选 Default/不冷加载/不排队 |
| `snapshot_id` 纯空白/padded/`CURRENT`/错/未知/非驻留 | 409 | `snapshot_mismatch` | raw 不 trim；admission 前且先于业务 limit/prefix；零 load/queue/execution |
| 驻留 pin 后 limit 0/>100/非 ASCII digits/前导非法符号/溢出等 | 400 | `bad_request` | 共享 handler；不 clamp；合法前导零按数值 |
| 驻留 pin 后 prefix 缺失/空/NUL/>4096 UTF-8 bytes | 400 | `bad_request` | 共享 handler；4096 bytes 合法边界；`/`、`\` 是字面字节 |
| 成功（含 nohit、K/K+1 跨 name bucket、1/20/99/100、4096 baseline、loadable scale） | 200 | — | 闭集五字段；与默认同代成功 payload 逐字节 parity |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| 库 `Storage`/序列化/panic | 500 | `internal` | sanitized；不伪造不可复现存储错误，复用共享映射 |
| worker 内部错误 | 500 | `internal` | sanitized，不泄漏 root/SQL/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；retained 复用
`api_error_response` 与原 typed error mapping。standalone 默认
`GET /api/v1/symbols/name-prefix` 行为/响应不变；retained 仅显式 opt-in 嵌入
固定代选择与 ownership harness，不宣称默认 production 热切换或部署，也不
表示整个 #34 完成。

## 真实测试与范围

`crates/xref-server/tests/retained_http_symbols_name_prefix.rs`（5 项）：

- **固定 Git A/B/C + 独立 SQLite 原始 symbol rows oracle/路由/parity/query**：
  真实 Git A/B/C clean commit（每次 commit 后 `git status --porcelain` 为空并
  校验 manifest `source_revision.commit`）构建三个 generation，再通过既有
  `Store::upsert_symbol`/`upsert_external_symbol` 注入各代独立的原始 symbols
  行：每代包含 101 个同名 `dup`（前几条含 scip/external/ns、l1/cpp/method/
  ClassDup、l1/c/function/NULL container 变体）、100 个 `hundred`、98 个
  `cross` + 2 个 `cross_extra`、7/8 个 `seven_i`/`eight_i`、字面特殊名
  （大小写、NFC/NFD、中文/空格、NBSP、`%`/`%25`/`%2B`/`+`/`_`/`*`、单空格/
  首尾空格/no-trim）与无 location 的 `ext_orphan`；真实 Git 源文件提供带
  location 的 source symbols（如 `seed_alpha`/`seed_beta`/`seed_only_c`），
  各代变体名与 snapshot-specific symbol_id 均不同（测试断言 dup id 三代
  互异、orphan location=0、source locations>0）。独立 oracle 直接读取
  SQLite `symbols(id,name,scheme,kind,lang,container)` 全部原始行，按
  `name` UTF-8 字节升序再 id 升序过滤 `starts_with`，逐字段/字节对拍
  retained 与同代 default HTTP（含 content-length/content-type/bytes
  parity）；覆盖 100/101 同名身份 K=1/20/99/100、K+1 截断、cross 98/99/100
  跨 name bucket、7/8 恰 K/K+1、NULL container/同名异 scheme-kind-lang-
  container 不合并、orphan no-location 保留、字面特殊前缀与 raw URL 一次
  decode（`+`→空格、`%2B`、`%25`、双编码负控）、encoded key `%70refix`、
  4096/4097 ASCII/多字节边界、NUL 400、`/`/`\` 字面 200 nohit、严格 query
  白名单/重复/畸形/非法 UTF-8 400 parity、missing/empty pin 400 先于
  admission、非驻留/空白/padded/CURRENT/未知 pin 409 先于业务且零
  admission/queue/load、5000 前导零+100 合法/101 typed 400、显式 HEAD 405
  Allow GET 空 body 零 admission/queue/load、其它方法 405、旧 30 构造器路径
  404、新 19 路由挂载且 context/health/file/history/status 404；
  CURRENT/manifest/主文件/pack/repo 指纹不变、history=0；dirty C/live
  untracked 不污染 A/B/C 捕获 rows（SQLite 行指纹不变）。
- **deadline/构造器兼容**：默认与显式 deadline symbols/name-prefix 200 且
  逐字节 parity/oracle；`_with_deadline(ZERO)` 下 symbols/name-prefix 与
  symbols/files/tree/include/file_symbols/xref_spans/relationships/
  tree_descendants/file_find/files_prefix/files_basename/
  files_basename_prefix 全部 200 parity，search 仍 typed 504
  `search_deadline_exceeded` 且 slot/permit/checkout 回收；旧 search/
  relationships/tree_descendants/file_find/files_prefix/files_basename/
  files_basename_prefix 零 deadline 构造器 `symbols/name-prefix` 404；
  无 default service 缺/空 pin 400 且坏 pin 409，零 admission/load，显式
  驻留 pin 200 与默认字节 parity、不产生 default。
- **admission/queue/timeout/queued RST/no-idle**：真实 TCP 单 worker/单 queue
  slot：unknown/duplicate/malformed/missing/empty pin、非驻留 C pin+非法
  business（NUL prefix/limit=0）、空白 pin 不排队零 execution/zero load；
  驻留 A 坏 limit/坏 prefix（NUL）真实排队后释放返回 400 并与默认同代字节
  parity；有效固定 A 请求排队后 default A→B 切换仍返回 A oracle、A 不可
  release、saturation 503 busy/retry-after 1；checkout 占用时 A 503 no-idle
  且 B 可读、释放恢复；真实 TCP zero-linger 排队 RST 清理 waiter 零额外
  execution；零 search deadline + 150ms queue_timeout 服务中驻留 A 坏 limit
  排队至 503 busy（非 504），释放后 400，有效请求 queue timeout 503 零额外
  execution、B 正常；history=0、只读指纹不变。
- **body gate/HEAD/direct drop/RST ownership**：确定性 middleware gate 卡住
  首帧；gate 时 admission idle、default A→B 后 B 可读、A release
  PoolStillReferenced、C pin CapacityExceeded；HEAD 显式 405/Allow GET/
  空 body 且零 extraction/query/release/admission（held GET 仍持 A）；normal
  drain 字节一致释放 A、加载 C 读取；独立直接 Router 未 poll Response drop
  释放 A、C 可读；zero-linger RST 命中 gate 释放 A、C 可读；history
  pending/active=0、只读指纹不变。
- **真实 HTTP 100k synthetic metadata**：真实 Git 小仓库种子 generation +
  SQLite transaction 直接注入 100,000 条 `symbols` 行（101 `many` + 2
  `many_extra` + 100 `hundred` + 3 `mid` + 1 `mid_extra` + 99,793 unrelated
  合成名；另有 seed 解析符号，共 100,001 行），通过真实 retained/default
  TCP HTTP 查询 `many`（缺省/1/前导零 20/100）、`many_extra`、`mid`（K=2/3/4
  跨 bucket 恰 EOF）、`hundred`（1/20/99/100/前导零 100）、`missing`，逐字段
  对拍独立 raw SQLite/name-byte-id oracle 并与默认同代字节 parity；明确标注
  该 100k fixture 是注入合成 metadata，不冒充全量 Git/真实符号提取语料；
  #102/#103 library 10k/100k bounded work 由 `crates/xref-index/src/
  symbol_prefix.rs` 既有单测复跑验证。CURRENT/index/repo 指纹不变、
  history=0。
- 未声称生产热切换/部署/自动 GC/其他新路由或新查询/排序/过滤/预算语义；
  不可复现 `Storage` 500 未伪造触发（仅共享 handler 映射与既有单测）；既有
  默认 serve/context/CLI/MCP/Web/OpenAPI/schema/索引格式与 #74/#87/#89/#90/
  #222/#224 既有行为未改；范围仅显式 opt-in retained
  `GET /api/v1/symbols/name-prefix` adapter。
