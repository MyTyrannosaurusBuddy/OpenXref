# Opt-in retained 固定代符号名子串 Top-K HTTP 适配（#230 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在 #227 的二十条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`、`GET /api/v1/tree/descendants`、
`GET /api/v1/file/find`、`GET /api/v1/files/prefix`、
`GET /api/v1/files/basename`、`GET /api/v1/files/basename-prefix`、
`GET /api/v1/symbols/name-prefix`、`GET /api/v1/symbols/location`）之外，
挂载既有 loopback-only 显式 opt-in 读路由
`GET /api/v1/symbols/name-substring`（#108/#109，docs/api-v1 §8.8）：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；
  symbol-name substring 与其余无 deadline 路由不受该 deadline 影响）。
- `..._symbols_name_substring_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一二十一条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；symbol-name substring 无搜索期限。

既有三十四构造器（#191 至 #227 的默认/显式 deadline 构造器）保持原路径集
不变（`symbols/name-substring` 仍 404），默认/显式 search deadline 语义兼容；
不修改默认 `serve()`、`AppState`、默认 Router、`/api/v1/context` 接入、
CLI/MCP/Web、OpenAPI/公开 schema、索引格式、搜索 deadline、管理/GC/部署、
`validate_symbols_name_substring_query_parameters`/`V1SymbolsNameSubstring`/
`v1_symbols_name_substring_in`/`Searcher::symbol_name_substring_top_k`/
`symbol_name_substring_api_error` 语义，也不新增其他符号接口或改变旧路由。
新 retained constructor 是显式嵌入 opt-in，不改变 standalone 默认禁用
`409 symbol_name_substring_unavailable`、`--symbol-name-substring` loopback
gate 或默认 capability 暴露；本构造器是程序化嵌入显式选择，不声称自行控制
caller 的 bind，不新增公开监听路径，部署侧仍须遵守 loopback-only 边界。
该适配不代表整个 #34 完成。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `validate_symbols_name_substring_query_parameters`、
  `ApiQuery<V1SymbolsNameSubstring>`、`v1_symbols_name_substring_in`、
  `Searcher::symbol_name_substring_top_k`、`symbol_name_substring_api_error`、
  `symbol_name_substring_outcome_str` 与 `owned_json_response`；无第二套查询、
  排序、过滤、预算、位置 join 或 fallback。retained service 侧
  `symbol_name_substring_json` 在 admission 前捕获固定 generation pool
  ownership，单次 `execute_prepared` 执行，`RetainedResponse` ownership guard
  沿响应 body stream 完整生命周期。新 retained handler 直接调用共享
  `v1_symbols_name_substring_in`（显式 opt-in 已由构造器完成），不经过
  standalone disabled flag handler。
- **Query 严格三参数白名单**：仅 `snapshot_id`、`substring`、`limit`；
  一次 form/percent decode，不写回、不二次 decode；未知 key、重复 decoded key
  （含 urlencoded 等价拼写）、畸形 percent-encoding、非法 UTF-8 均先于
  selector 400 `bad_request`。未知参数不忽略。编码已知 key/value 只解码一次
  后使用（如 `%73napshot_id`、`%73ubstring`、`%6Cimit`）。
- **raw pin 必填非空不 trim**：`snapshot_id` 缺失或显式空字符串在 admission
  前 400 `bad_request`，不选择 `Default`、不冷加载、不排队/执行。非空 raw
  pin 按原始字节字面 `Pinned` 选择：纯空白、前后空白/padded、`CURRENT`、
  旧/未知/非驻留 pin 均不匹配。非驻留/错 pin 在 `limit`/`substring` 解析与
  校验之前 409 `snapshot_mismatch`，且零 admission/queue/execution/load；
  绝不回落 CURRENT、cold-load、读取工作树或按同名/别名/另一快照兜底。该路由
  没有 Default 选择器。
- **驻留后共享 handler**：`substring` 经一次 form/URL 解码后按 UTF-8 字面
  使用：非空、无 NUL、<=4096 UTF-8 bytes（4096 合法边界，4097/多字节 4098
  拒绝 400）；不 trim、不折叠大小写、不做 Unicode 归一化（NFC/NFD 不同字节
  保持不同），空格/中文/emoji/`%`/`_`/`*`/`+` 均为普通字面字符，`+` 按 form
  解码为空格、字面 `+` 需 `%2B`、字面 `%` 用 `%25`、`%2525` 一次解码为
  `%25` 非双重解码；`/`、`\` 也是合法普通字节（no-hit 非路径错误）。
  `limit` 严格 ASCII 十进制 `1..=100` 默认 20，合法前导零（含 5000 个前导零
  + 20/100）按数值解析回显，不 clamp；0/101/溢出/签名/小数/空白/非 ASCII
  数字等 400 `bad_request`。
- **成功响应闭集**：恰好五个顶层字段 `snapshot_id`、`substring`、`limit`、
  `entries`、`outcome`；`entries` 每项恰好六个身份字段 `symbol_id`（固定
  snapshot-specific SQLite i64 id）、`name`、`scheme`、`kind`、`lang`、
  `container`（SQL NULL -> JSON null），按 `(name UTF-8 bytes ASC, symbol_id
  ASC)` 严格升序；同名不同 scheme/kind/lang/container 身份永不合并；不 join
  location/path、不按可导航性过滤，orphan/external/no-location 保留；无
  `total`/`cursor`/`next_cursor`/`work`/位置字段。与同代启用默认 HTTP
  server 的 `GET /api/v1/symbols/name-substring` 成功及同代业务/query 错误
  payload 逐字节一致（含 `Content-Length`/`Content-Type`）；非驻留/错 pin
  使用 retained service 既有 typed 409 `snapshot_mismatch` envelope
  （status/code 相同，message 为 service 兼容差异，无 default/冷加载/回落）。
- **三态 outcome（绝不压平）**：
  - `complete`：有序游标读尽（实际扫描行数 <4096），`entries` 至多 K 个匹配，
    可为空（真实完整空结果）或恰 K 个（无更多匹配）；
  - `truncated`：观察到第 K+1 个匹配后立即停止，`entries` 为前 K 个，可证还有
    更多；即使第 K+1 匹配恰为第 4096 扫描行也优先 `truncated`；
  - `budget_exhausted`：独立扫描预算 4096 行先到且未观察到 K+1，`entries`
    为预算内已见匹配（可为空、可非空、可恰 K），是否还有更多未知；即使真实
    匹配位于前 4096 行之外或条目为空，也绝不被映射为 404/`complete` 或新字段。
  4096 行扫描后未扫描第 4097 行；K=4/5/100 等边界与真实游标算法逐项对拍，
  不把 4096 scan 声称为全库搜索（默认 capability 仍如实声明
  `covers_large_index_full_scan=false` 与 `limitation`）。
- **库 typed 错误映射**：`InvalidLimit`/`InvalidSubstring` -> 400
  `bad_request`；`SnapshotMismatch` -> 409 `snapshot_mismatch`；`Storage` ->
  500 `internal`（sanitized 通用消息，不泄露 SQL/内部路径/表名）。本适配复用
  共享 handler 与原 `symbol_name_substring_api_error` 映射；真实可达 500 由
  retained 测试删除 `symbols` 表后与同代启用默认 HTTP 逐字节 parity 验证，
  不伪造不可达 500 状态。

## 准入、ownership 与 HEAD

- 选择发生在 admission 之前：有效 pinned selector 在 `PreparedRequest` 进入
  #188 bounded admission 前固定 selected generation pool ownership；覆盖排队、
  checkout、查询、序列化与 HTTP body 生命周期；default A→B 切换不改变已排队/
  已捕获的 A 请求（raw pin 必填，路由不存在隐式 default 请求）；旧 A held
  response 期间 B 可独立调度/读取。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接 -> 503 `busy` `retryable=true` +
  `retry-after: 1`；提取/缺空 pin/非驻留 pin 错误在 admission 前拒绝不排队；
  驻留 invalid `substring`/`limit` 在共享 handler 内校验，真实排队，sole
  worker 被占用时持 gate 至 queue timeout 返回 503 `busy`（zero search
  deadline 不导致 504），释放 worker 后同一非法输入返回既有 typed 400。客户端
  queued 阶段真实 TCP zero-linger RST 清理 waiter 计入
  `queue_cancelled_total` 且不启动 blocking work；有效请求 queue timeout 返回
  503 `busy` 且不增加 execution。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、直接 Router 未 poll Response drop、真实 TCP zero-linger RST 均只在
  body/guard drop 时释放；A body 持有时 B 可读、A 不能 `release_resident`
  （`PoolStillReferenced`）、C `pin_generation` 容量拒绝；drain/RST/drop 后
  释放、A 可 release、C 可加载。不创建 history session（active/pending=0），
  不隐式加载 generation。
- 与默认 `GET /api/v1/symbols/name-substring` 一致显式 `get(...).head(...)`：
  HEAD 返回 **405** `Allow: GET`、空 body，并在路由 handler 直接返回，零
  extraction/query/release/admission/DB 工作；POST/PUT/DELETE/PATCH/OPTIONS
  为 405。默认 standalone disabled 路由仍返回
  `409 symbol_name_substring_unavailable`，禁用状态下 HEAD 仍 405 不穿透 GET；
  capabilities 默认禁用/显式启用状态、loopback/scan-limit/limitation 字段
  与旧 flags 保持不变。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments，
  不重建/新增 generation；Git fixture 工作树/`.git`/对象库指纹保持不变。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 未知/重复/畸形 percent/invalid UTF-8 query key/value | 400 | `bad_request` | 白名单校验先于 selector；未知参数不忽略 |
| 缺失/空 `snapshot_id` | 400 | `bad_request` | admission 前；不选 Default/不冷加载/不排队 |
| `snapshot_id` 纯空白/padded/`CURRENT`/旧/未知/非驻留 | 409 | `snapshot_mismatch` | raw 不 trim；admission 前且先于 limit/substring；零 load/queue/execution |
| 驻留 pin 后 `substring` 缺失/空/NUL/>4096 UTF-8 bytes | 400 | `bad_request` | 共享 handler；4096 合法；`/`/`\` 合法字面 |
| 驻留 pin 后 limit 0/>100/非 ASCII/签名/溢出/空白 | 400 | `bad_request` | 共享 handler；不 clamp；合法前导零按数值 |
| 成功 complete（含空/恰 K）/truncated（K+1）/budget_exhausted（4096 行先到） | 200 | — | 闭集五字段；与默认同代成功 payload 逐字节 parity |
| 默认 standalone 未用 `--symbol-name-substring` | 409 | `symbol_name_substring_unavailable` | 仅默认 router/CLI 不变；新 opt-in retained constructor 不影响 |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| 库 `Storage`/内部失败（如缺 `symbols` 表） | 500 | `internal` | sanitized，无 SQL/表名/路径；与启用默认 HTTP 逐字节 parity |
| worker 内部错误 | 500 | `internal` | sanitized，不泄漏 root/SQL/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；retained 复用
`api_error_response` 与原 typed error mapping。standalone 默认
`GET /api/v1/symbols/name-substring` 行为/响应及 loopback gate 不变；retained
仅显式 opt-in 嵌入固定代选择与 ownership harness，不宣称默认 production
热切换、公开监听路径或部署，也不表示整个 #34 完成。

## 真实测试与范围

`crates/xref-server/tests/retained_http_symbols_name_substring.rs`（6 项）：

- **固定 Git A/B/C + 明确标注合成 SQLite metadata + 独立 oracle/parity/三态**：
  真实 Git clean A/B/C 三个 generation（每次 commit 后 `git status --porcelain`
  为空并校验 manifest `source_revision.commit`）。真实 Git 源文件含
  `src/dual_a.c`/`src/dual_b.c` 同名 `shared_name`、`src/needle.c`
  start/middle/tail/case `needle` 函数、`src/alpha.c`、rename `old_name`→
  `new_name`→`newer_name`、B/C 增删 `b_only_needle`/`c_only_needle`；通过 raw
  `git show commit:path` 提取真实 C 函数名并与 SQLite `origin='tree-sitter'`
  行集合对拍。每代经既有 `Store` 额外注入**明确标注为合成、非真实 Git 源**的
  SQLite metadata：25 个同名 `dup_needle` 异 scheme/kind/lang/container（含
  SQL NULL、external/method）、7/8 个 `seven_needle_*`/`eight_needle_*`、
  100 个 `rank_needle_*`（K100 恰 K 与 K99/K+1）、Unicode NFC/NFD/中文/
  空格/首尾空格/`%`/`_`/`*`/`+`/`%2B`/`%25`/大小写/邻近名、no-location
  `ext_orphan`、跨代相同裸 id `700001` 映射 `cross_needle_a/b/c` 不同身份；
  合成名均断言不在 raw Git 源集合。独立 oracle 直接读取 SQLite 全部 symbols
  行，按 `(name UTF-8 bytes, id)` 手工排序（并与 SQLite `ORDER BY name ASC,id
  ASC` 对拍），按字面子串过滤、K+1 lookahead 与 4096 扫描预算模拟三态；逐项
  对拍 retained 与同代启用默认 HTTP 的精确 bytes/`Content-Length`/
  `Content-Type`。覆盖 K1/20/99/100、default、complete 空/非空/恰 K、
  truncated K+1、同名异身份、orphan 无 location、真实 Git rename 代隔离、
  dirty 工作树/CURRENT tombstone 不漂移、literal Unicode/NFC/NFD/大小写/
  空格/`+`（raw form）+`%2B`/`%25`/`%2525`/`_`/`*`、start/middle/tail/
  邻近/case 否定、一次编码 encoded key/value、指纹无写、history=0。
- **4096/4097 预算边界与三态真实可达**：独立临时真实 Git seed（真实
  `zz_needle_late` 函数位于排序末尾第 4098 行）+ 明确标注合成注入 4091 条
  `same_prefix` 与 6 条 `z_needle_0..5`；断言 raw SQLite `ORDER BY name,id`
  行位置精确（4092..4096 `z_needle_0..4`、4097 `z_needle_5`、4098 真实
  `zz_needle_late`）。`same_prefix` K1 提前 truncated scanned=2；`needle`
  K4 在第 4096 行观察第 5 个匹配 → `truncated` 前 4 条（预算边界截断优先）；
  K5/6/100 扫描恰 4096 行且第 4097 行未扫描 → `budget_exhausted`（K5 恰 K
  条、K6/100 少于 K 条），非 complete/truncated；`z_needle` K4 truncated、
  K5 budget_exhausted 恰 K；预算外真实匹配 `needle_late` 返回 200
  `budget_exhausted`+`[]`（非 404/complete），无命中 `no_such_substring` 在
  4098 行库中同样 budget_exhausted+`[]`；所有查询与独立 oracle 及同代启用
  默认 HTTP 精确 bytes parity，指纹无写。
- **deadline/构造器/路由/严格 query/pin/HEAD/default disabled**：新 21 路由
  全部挂载（前 20 + name-substring），前 20 代表路由回归（name-prefix/
  location/search 等 200 parity），未挂载默认/其它路由 404；旧 34 构造器对
  name-substring 全部 404；`_with_deadline(ZERO)` 下 name-substring 与所有无
  deadline retained 路由 200，search 仍 typed 504 且 slot/permit 回收；严格
  三参数白名单/重复/编码 key/未知/畸形 percent/UTF-8/截断 UTF-8/空 substring/
  NUL/4097 字节 400 parity；4096 字节 ASCII 与多字节合法边界及字面 `/`/`\`
  200；5000 前导零 +20/100 合法，0/101/溢出 400；缺/空 pin 400；resident/
  padded/空白/CURRENT/非驻留 pin 409 先于业务且零 admission/load；HEAD 405+
  Allow GET 空 body 零 admission、POST 等 405、HEAD 后 GET 不变；默认 disabled
  server GET 409 `symbol_name_substring_unavailable`、HEAD 仍 405、capabilities
  禁用/启用状态及 limits/loopback/scan-limit/limitation 与旧 flags 不变；
  只读指纹不变。
- **真实 TCP admission/queue/timeout/queued RST/no-idle**：单 worker/单 queue
  slot：unknown/duplicate/malformed/missing/empty pin、非驻留 C+非法业务、
  空白 pin 不排队零 execution/zero load；驻留 A 空 substring/limit0/101/NUL
  真实排队后释放返回 400 并与默认同代精确字节 parity；有效固定 A 请求排队后
  default A→B 切换仍返回 A oracle，A 不可 release、saturation 503 busy/
  retry-after 1；checkout 占用时 A 503 no-idle 且 B 可读、释放恢复；真实 TCP
  zero-linger 排队 RST 清理 waiter 零额外 execution；零 search deadline +
  150ms queue_timeout 服务中驻留 A 非法参数排队至 503 busy queue exceeded
  （非 504），释放后 400；有效请求 queue timeout 503 零额外 execution、B 正常；
  history=0、只读指纹不变。
- **body gate/HEAD/direct drop/RST ownership**：确定性 middleware gate 卡住
  首帧；gate 时 admission idle、default A→B 后 B 可读、A release
  PoolStillReferenced、C pin CapacityExceeded；HEAD 显式 405/Allow GET/
  空 body 且零 admission（held GET 仍持 A）；normal drain 字节一致释放 A、
  加载 C 读取；独立直接 Router 未 poll Response drop 释放 A、C 可读；
  zero-linger RST 命中 gate 释放 A、C 可读；history pending/active=0、只读
  指纹不变。
- **真实 storage failure sanitized 500**：在 pool 打开后删除真实 generation
  SQLite 的 `symbols` 表，retained 与同代启用默认 HTTP 均返回 500 `internal`
  逐字节 parity、闭集 envelope、无 entries/outcome/work，消息不含表名/
  SQLite/`no such table`/SQL/索引路径，不伪造不可达 500。
- 未声称生产热切换/部署/公开监听路径/自动 GC/其他新路由或新查询/排序/过滤/
  预算语义；合成 SQLite rows 明确标注非真实 Git 源；既有默认 disabled
  `409 symbol_name_substring_unavailable`、`--symbol-name-substring` loopback
  gate、capabilities/OpenAPI/schema/索引格式与 #191-#227 既有行为未改；范围
  仅显式 opt-in retained 第 21 条 `GET /api/v1/symbols/name-substring` adapter。

复现：

```bash
cargo test --locked -p xref-server --test retained_http_symbols_name_substring -- --test-threads=1
cargo test --locked -p xref-server --test symbol_name_substring -- --nocapture
cargo test --locked -p xref-server --lib symbol_name_substring_error_mapping -- --nocapture
cargo test --locked -p xref-cli --test symbol_name_substring_serve -- --nocapture
cargo test --locked -p xref-index --test symbol_name_substring -- --nocapture
```
