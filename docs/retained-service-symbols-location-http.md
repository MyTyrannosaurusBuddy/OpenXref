# Opt-in retained 固定代符号单身份定位 HTTP 适配（#227 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在 #225 的十九条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`、`GET /api/v1/tree/descendants`、
`GET /api/v1/file/find`、`GET /api/v1/files/prefix`、
`GET /api/v1/files/basename`、`GET /api/v1/files/basename-prefix`、
`GET /api/v1/symbols/name-prefix`）之外，挂载既有固定快照单身份定位路由
`GET /api/v1/symbols/location`（#104/#105）：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；
  symbol location 与其余无 deadline 路由不受该 deadline 影响）。
- `..._symbols_name_prefix_symbols_location_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一二十条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；symbol location 无搜索期限。

既有三十二构造器（#191 至 #225 的默认/显式 deadline 构造器）保持原路径集不变
（`symbols/location` 仍 404），默认/显式 search deadline 语义兼容；不修改默认
`serve()`、`AppState`、默认 Router、`/api/v1/context` 接入、CLI/MCP/Web、
OpenAPI/公开 schema、索引格式、搜索 deadline、管理/GC/部署、
`validate_symbols_location_query_parameters`/`V1SymbolsLocation`/
`v1_symbols_location_in`/`Searcher::symbol_location_by_id`/
`symbol_location_api_error` 语义，也不新增其他符号接口或改变旧路由，不新增
生产 CLI/router 选项、CURRENT 热切换、GC/删除、部署或 MCP/Web 行为。新
retained constructor 是显式嵌入 opt-in，不改变 standalone 默认 serve/CLI/MCP/
Web 政策，也不表示整个 #34 完成。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `validate_symbols_location_query_parameters`、
  `ApiQuery<V1SymbolsLocation>`、`v1_symbols_location_in`、
  `Searcher::symbol_location_by_id`、`symbol_location_api_error` 与
  `owned_json_response`；无第二套查询、排序、过滤、坐标计算、存储或预算。
  retained service 侧 `symbol_location_json` 在 admission 前捕获固定
  generation pool ownership，单次 `execute_prepared` 执行，`RetainedResponse`
  ownership guard 沿响应 body stream 完整生命周期。
- **Query 严格两参数白名单**：仅 `snapshot_id`、`symbol_id`；一次 form/percent
  decode，不写回、不二次 decode；未知 key、重复 decoded key（含 urlencoded
  等价拼写）、畸形 percent-encoding、非法 UTF-8 均先于 selector 400
  `bad_request`。未知参数不忽略。编码已知 key/value（如 `%73napshot_id`、
  `%73ymbol_id`、`%31`）只解码一次后使用。
- **raw pin 必填非空不 trim**：`snapshot_id` 缺失或显式空字符串在 admission
  前 400 `bad_request`，不选择 `Default`、不冷加载、不排队/执行。非空 raw
  pin 按原始字节字面 `Pinned` 选择：纯空白、前后空白/padded、`CURRENT`、
  旧/未知/非驻留 pin 均不匹配。非驻留 pin 在 `symbol_id` 解析/校验之前 409
  `snapshot_mismatch`，且零 admission/queue/execution/load；绝不回落
  CURRENT、cold-load、读取工作树或按同名/别名/另一快照兜底。该路由没有
  Default 选择器；无 default 的 service 也要求显式有效 pin。
- **驻留后共享 handler**：`symbol_id` 严格 ASCII 十进制正 int64，无签名/前导
  空白/小数/十六进制/科学计数/全角数字；`0`、空、`-1`、`+1`/`%2B1`、溢出、
  NUL、非法 UTF-8、`1.0`、`0x10`、`1e2`、`%201`、`1%20`、`%EF%BC%91` 等
  400 `bad_request`；合法前导零（含 5000 个前导零 + 合法正 id）按数值解析，
  不 clamp；`i64::MAX` 是合法输入（已对 `i64::MAX` 身份行定位）。未知
  正身份 404 `not_found`。
- **成功响应闭集**：located 顶层恰好 `snapshot_id`、`symbol_id`、`name`、
  `scheme`、`kind`、`lang`、`container`、`status:"located"` 与 `location`；
  `location` 恰好 `location_id`、`path`、`role`、`start_byte`、`end_byte`、
  `line`、`col`、`end_line`、`end_col`。`path` 为已装载快照校验过的
  repo-relative 路径；`role` 为 #104 原始存储 role（`definition` /
  `declaration` / 其它，绝不改写）；`start_byte`/`end_byte` 是 **0-based UTF-8
  字节半开区间**；`line`/`col`/`end_line`/`end_col` 是原样存储的 **1-based
  行号 / 1-based 字节列**（不重算、不换算 UTF-16）。不返回 `work`/vm steps/
  访问行数，不重扫/重排目标之外符号。`no_readable_location` 仍返回同一身份
  字段，但**完全不带 `location` 字段**（不是 `null`）；orphan/external、无
  location 行、全坏行均与之明确区分，未知身份 404。与同代启用默认 HTTP
  server 的 `GET /api/v1/symbols/location` 成功及同代业务/query 错误 payload
  逐字节一致（含 `Content-Length`/`Content-Type`）；非驻留/错 pin 使用
  retained service 既有 typed 409 `snapshot_mismatch` envelope（status/code
  相同，message 为 service 兼容差异，无 default/冷加载/回落）。
- **库 typed 错误映射**：`SnapshotMismatch` -> 409 `snapshot_mismatch`；
  `UnknownSymbol` -> 404 `not_found`；`LocationLimitExceeded`（4097 个候选行
  且此前无有效 definition）-> 独立 500 `symbol_location_limit_exceeded`（非
  `no_readable_location`/404/generic internal，脱敏且无 work/path/SQL）；
  `Storage` -> 通用 500 `internal`（sanitized 通用消息，不泄露 SQL/内部路径/
  本机目录）。本适配复用共享 handler 与原 `symbol_location_api_error` 映射；
  `crates/xref-server/src/lib.rs` 既有
  `symbol_location_error_mapping_splits_404_409_limit_and_sanitized_500` 覆盖
  storage 注入脱敏；本测试另以缺失 `symbol_locations` 表与损坏 schema
  （重命名 `role` 列）真实触发可达 500 `internal` 并与同代默认 HTTP 逐字节
  parity。

## 准入、ownership 与 HEAD

- 选择发生在 admission 之前：有效 pinned selector 在 `PreparedRequest` 进入
  #188 bounded admission 前固定 selected generation pool ownership；覆盖排队、
  checkout、查询、序列化与 HTTP body 生命周期；default A→B 切换不改变已排队/
  已捕获的 A 请求（raw pin 必填，路由不存在隐式 default 请求）；旧 A held
  response 期间 B 可独立调度/读取。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接 -> 503 `busy` `retryable=true` +
  `retry-after: 1`；提取/缺空 pin/非驻留 pin 错误在 admission 前拒绝不排队；
  驻留 invalid `symbol_id` 在共享 handler 内校验，真实排队，sole worker 被
  占用时持 gate 至 queue timeout 返回 503 `busy`（zero search deadline 不导致
  504），释放 worker 后同一非法输入返回既有 typed 400。客户端 queued 阶段
  真实 TCP zero-linger RST 清理 waiter 计入 `queue_cancelled_total` 且不启动
  blocking work；有效请求 queue timeout 返回 503 `busy` 且不增加 execution。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、直接 Router 未 poll Response drop、真实 TCP zero-linger RST 均只在
  body/guard drop 时释放；A body 持有时 B 可读、A 不能 `release_resident`
  （`PoolStillReferenced`）、C `pin_generation` 容量拒绝；drain/RST/drop 后
  释放、A 可 release、C 可加载。不创建 history session（active/pending=0），
  不隐式加载 generation。
- 与默认 `/api/v1/symbols/location` 一致显式 `get(...).head(...)`：HEAD 返回
  **405** `Allow: GET`、空 body，并在路由 handler 直接返回，零
  extraction/query/release/admission/DB 工作；POST/PUT/DELETE/PATCH/OPTIONS
  为 405。未挂载路径（旧 32 构造器 `symbols/location`、新构造器
  context/health/stats/capabilities/workspace/snapshots/file/history/diff/
  search/ast/name-substring/name-qualified/location-extra 等）404。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments，
  不重建/新增 generation；Git fixture 工作树/`.git`/对象库指纹保持不变。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 未知/重复/畸形 percent/invalid UTF-8 query key/value | 400 | `bad_request` | 白名单校验先于 selector；未知参数不忽略 |
| 缺失/空 `snapshot_id` | 400 | `bad_request` | admission 前；不选 Default/不冷加载/不排队 |
| `snapshot_id` 纯空白/padded/`CURRENT`/旧/未知/非驻留 | 409 | `snapshot_mismatch` | raw 不 trim；admission 前且先于 symbol_id 解析；零 load/queue/execution |
| 驻留 pin 后 `symbol_id` 缺失/空/0/签名/小数/空格/非 ASCII/溢出等 | 400 | `bad_request` | 共享 handler；不 clamp；合法前导零与 i64 MAX 合法 |
| 未知正 `symbol_id` | 404 | `not_found` | 共享错误 envelope，无 status/location/work |
| 未知身份无 location 行 / orphan/external / 全坏行 | 200 | — | `no_readable_location`，同身份无 `location` 字段 |
| 4097 候选行且无有效 definition | 500 | `symbol_location_limit_exceeded` | #104 独立硬上限错误，脱敏无 work；非 no-readable/404/internal |
| 旧 layout/损坏 schema/库 Storage | 500 | `internal` | sanitized 通用消息；复现缺失表与损坏列并默认 parity |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| 成功 located | 200 | — | 闭集身份+status+九字段 location；与默认同代逐字节 parity |
| worker 内部错误 | 500 | `internal` | sanitized，不泄漏 root/SQL/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；retained 复用
`api_error_response` 与原 typed error mapping。standalone 默认
`GET /api/v1/symbols/location` 行为/响应不变；retained 仅显式 opt-in 嵌入
固定代选择与 ownership harness，不宣称默认 production 热切换或部署，也不
表示整个 #34 完成。

## 真实测试与范围

`crates/xref-server/tests/retained_http_symbols_location.rs`（5 项）：

- **固定 Git A/B/C + 独立 SQLite/raw Git oracle + prefix→location + 硬上限**：
  真实 Git clean A/B/C 三个 generation（每次 commit 后 `git status --porcelain`
  为空并校验 manifest `source_revision.commit`）。真实 Git 源文件含
  `src/dual_a.c` / `src/dual_b.c` 同名 `shared_name`、`include/decl.h` 真实
  declaration-only `decl_only_missing`、`src/impl.c` 同文件 declaration+
  definition `api_fn`、CRLF+汉字/emoji `src/crlf_utf8.c`、UTF-8
  `src/utf8.c`、literal Unicode/空格/%/+/emoji 路径 `SPECIAL_PATH`
  （`src/中文 空格+%2B😀.c` 含真实 `gamma` 与 `shared_name`）、rename 旧/新
  名、B/C 增删文件。每代经既有 `Store` 明确注入**合成受控 SQLite rows**
  （不冒充真实 Git 源符号）：`prio`（低 id declaration + 高 id definition
  检验 definition 优先）、`decl` 仅 declaration、`other` reference、
  `bad_fallback`（坏 definition 跳过回落 declaration）、`all_bad`（越界/
  根外文件/缺 file id/line 0/UTF-8 中字节/空 role 全跳过）、`orphan`
  external、`empty` 无行、跨代相同裸 id `900001` 映射不同 name/path、
  A 代 `i64::MAX` 身份、4096 行（末行有效 definition 成功）与 4097 行
  （末行 definition 不隐式选中，触发 500 `symbol_location_limit_exceeded`）。
  贯穿三代在**同一固定 pin** 上先走 #225 prefix 候选再逐个 id 请求 location，
  与独立 oracle（直接读 SQLite `symbols`/`symbol_locations` + raw
  `git show commit:path` blob 校验安全路径/大小/UTF-8 边界/1-based 行字节列/
  definition 优先/4096 上限）及同代默认 HTTP 逐字节/`Content-Length`/
  `Content-Type` 对拍；真实 C parser location 对 raw Git blob 验证字节范围
  恰覆盖符号名，`gamma` 独立从 raw Git blob 计算 UTF-8 byte col 并断言与
  UTF-16 col 不同；literal 路径精确回显；同名异身份、两代相同裸 id、真实
  声明-only、definition 优先、orphan/无行/坏行/未知（404）全部覆盖；旧
  `symbols`/prefix/refs/relationships 回归；CURRENT 置 tombstone 后 A/B/C
  仍只读各自固定代；持久化 CURRENT/manifest/主文件/pack/repo 指纹不变、
  history=0。
- **构造器/严格 query/pin/HEAD/zero deadline**：新 20 路由全部挂载
  （file/xref/file_history_pages/refs/blame/search/symbols/files/tree/
  include/file_symbols/xref_spans/relationships/tree_descendants/file_find/
  files_prefix/files_basename/files_basename_prefix/name_prefix/location），
  未挂载列出的默认/其它路由 404；旧三十二构造器对 location 全部仍 404；
  `_with_deadline(ZERO)` 下 location 与所有无 deadline retained 路由 200
  parity，search 仍 typed 504 `search_deadline_exceeded` 且 slot/permit/
  checkout 回收；location 在 zero deadline 下前后均 200 同字节；strict
  query 白名单/重复/编码 key/未知/非法 percent/UTF-8/截断 UTF-8 400 parity；
  缺/空 pin 400；驻留 blank/padded/CURRENT/unknown/nonresident pin 409 先于
  symbol_id（含缺失/0/bad/overflow）且零 admission/queue/load；resolved
  合法前导零（含 5000 零）200、长零 0/overflow 400、i64 MAX 合法；
  HEAD 405+Allow GET 空 body 零 extraction/admission/queue、POST/PUT/DELETE/
  PATCH/OPTIONS 405、HEAD 后 GET 不变；无 default service 缺/空 pin 400、
  坏 pin/非驻留 B 409 零 admission/load 且不产生 default，显式驻留 A 200
  逐字节 parity。
- **admission/queue/timeout/queued RST/no-idle**：真实 TCP 单 worker/单 queue
  slot：unknown/duplicate/malformed/missing/empty pin、非驻留 C pin+非法
  business（symbol_id=0）、空白 pin 不排队零 execution/zero load；驻留 A
  坏 symbol_id（0/缺/bad/overflow/%00）真实排队后释放返回 400 并与默认同代
  字节 parity；有效固定 A 请求排队后 default A→B 切换仍返回 A oracle、A 不可
  release、saturation 503 busy/retry-after 1；checkout 占用时 A 503 no-idle
  且 B 可读、释放恢复；真实 TCP zero-linger 排队 RST 清理 waiter 零额外
  execution；零 search deadline + 150ms queue_timeout 服务中驻留 A 坏
  symbol_id 排队至 503 busy（非 504），释放后 400，有效请求 queue timeout
  503 零额外 execution、B 正常；history=0、只读指纹不变。
- **body gate/HEAD/direct drop/RST ownership**：确定性 middleware gate 卡住
  首帧；gate 时 admission idle、default A→B 后 B 可读、A release
  PoolStillReferenced、C pin CapacityExceeded；HEAD 显式 405/Allow GET/
  空 body 且零 extraction/query/release/admission（held GET 仍持 A）；normal
  drain 字节一致释放 A、加载 C 读取；独立直接 Router 未 poll Response drop
  释放 A、C 可读；zero-linger RST 命中 gate 释放 A、C 可读；history
  pending/active=0、只读指纹不变。
- **旧 layout/损坏错误 sanitized 500**：分别用缺失 `symbol_locations` 表
  与损坏 schema（重命名 `role` 列）的真实 generation，retained 与同代默认
  HTTP 均返回 500 `internal` 逐字节 parity、闭集 envelope、无 status/
  location/work，消息不含表名/列名/SQL/本机路径，history 为 0。
- 未声称生产热切换/部署/自动 GC/其他新路由或新查询/排序/过滤/预算语义；
  合成 SQLite rows 明确标注非真实 Git 源；既有默认 `symbols`/location/
  name-prefix 路由、serve/context/CLI/MCP/Web/OpenAPI/schema/索引格式与
  #191-#225 既有行为未改；范围仅显式 opt-in retained
  `GET /api/v1/symbols/location` adapter。
