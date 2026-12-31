# Opt-in retained 固定代全限定符号精确 Top-K HTTP 适配（#232 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在 #230 的二十一条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`、`GET /api/v1/tree/descendants`、
`GET /api/v1/file/find`、`GET /api/v1/files/prefix`、
`GET /api/v1/files/basename`、`GET /api/v1/files/basename-prefix`、
`GET /api/v1/symbols/name-prefix`、`GET /api/v1/symbols/location`、
`GET /api/v1/symbols/name-substring`）之外，挂载既有 loopback-only 显式
opt-in 读路由 `GET /api/v1/symbols/name-qualified`（#118/#119，
docs/api-v1 §8.10）：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；qualified symbol
  exact 与其余无 deadline 路由不受该 deadline 影响）。
- `..._symbols_name_qualified_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一二十二条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；qualified symbol exact 无搜索期限。

既有三十六构造器（#191 至 #230 的默认/显式 deadline 构造器）保持原路径集
不变（`symbols/name-qualified` 仍 404），默认/显式 search deadline 语义兼容；
不修改默认 `serve()`、`AppState`、默认 Router、`/api/v1/context` 接入、
CLI/MCP/Web、OpenAPI/公开 schema、索引格式、搜索 deadline、管理/GC/部署、
`validate_symbols_name_qualified_query_parameters`、`V1SymbolsNameQualified`、
`v1_symbols_name_qualified_in`、`Searcher::symbol_name_qualified_top_k`、
`symbol_name_qualified_api_error`、`symbol_name_qualified_outcome_str` 语义，
也不新增其他符号接口或改变旧路由。新 retained constructor 是显式嵌入
opt-in，不改变 standalone 默认禁用
`409 symbol_name_qualified_unavailable`、`--symbol-name-qualified` loopback
gate 或默认 capability 暴露；本构造器是程序化嵌入显式选择，不声称自行控制
caller 的 bind，不新增公开监听路径，部署侧仍须遵守 loopback-only 边界。
该适配不代表整个 #34 完成。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `validate_symbols_name_qualified_query_parameters`、
  `ApiQuery<V1SymbolsNameQualified>`、`v1_symbols_name_qualified_in`、
  `Searcher::symbol_name_qualified_top_k`、`symbol_name_qualified_api_error`、
  `symbol_name_qualified_outcome_str` 与 `owned_json_response`；无第二套查询、
  排序、限定名拆分/猜测、补结果、位置 join 或 fallback。retained service 侧
  `symbol_name_qualified_json` 在 admission 前捕获固定 generation pool
  ownership，单次 `execute_prepared` 执行，`RetainedResponse` ownership guard
  沿响应 body stream 完整生命周期。新 retained handler 直接调用共享
  `v1_symbols_name_qualified_in`（显式 opt-in 已由构造器完成），不经过
  standalone disabled flag handler。
- **Query 严格四参数白名单**：仅 `snapshot_id`、`container`、`name`、`limit`；
  一次 form/percent decode，不写回、不二次 decode；未知 key、重复 decoded key
  （含 urlencoded 等价拼写）、畸形 percent-encoding、非法 UTF-8 均先于
  selector 400 `bad_request`。未知参数不忽略。编码已知 key/value 只解码一次
  后使用（如 `%73napshot_id`、`%63ontainer`、`%6Eame`、`%6Cimit`）。
- **raw pin 必填非空不 trim**：`snapshot_id` 缺失或显式空字符串在 admission
  前 400 `bad_request`，不选择 `Default`、不冷加载、不排队/执行。非空 raw
  pin 按原始字节字面 `Pinned` 选择：纯空白、前后空白/padded、带换行、
  `CURRENT`、旧/未知/非驻留 pin 均不匹配。非驻留/错 pin 在
  `limit`/`container`/`name` 解析与校验之前 409 `snapshot_mismatch`，且零
  admission/queue/execution/load；绝不回落 CURRENT、cold-load、读取工作树或
  按同名/别名/另一快照兜底。该路由没有 Default 选择器。
- **驻留后共享 handler**：`container` 与 `name` 各自独立、经一次 form/URL
  解码后按 UTF-8 字面使用：各自非空、无 NUL、<=4096 UTF-8 bytes（4096 合法
  边界，4097/多字节 4098 拒绝 400）；不 trim、不折叠大小写、不做 Unicode
  归一化（NFC/NFD 不同字节保持不同）、不按 `::`/`.` 拆分或猜测限定名、不
  把 `container`/`name` 互换或无 name-only fallback；空格/中文/emoji/`%`/
  `_`/`*`/`+`/`::`/`.`/`/`/`\` 均为普通字面字符，`+` 按 form 解码为空格、
  字面 `+` 需 `%2B`、字面 `%` 用 `%25`、`%2525` 一次解码为 `%25` 非双重
  解码。`limit` 严格 ASCII 十进制 `1..=100` 默认 20，合法前导零（含 5000 个
  前导零 + 20/100）按数值解析回显，不 clamp；0/101/溢出/签名/小数/空白/非
  ASCII 数字等 400 `bad_request`。
- **成功响应闭集**：恰好七个顶层字段 `snapshot_id`、`container`、`name`、
  `limit`、`entries`、`outcome`、`work`；`entries` 每项恰好六个身份字段
  `symbol_id`（固定 snapshot-specific SQLite i64 id）、`name`、`scheme`、
  `kind`、`lang`、`container`（匹配成功时 `container` 为精确非空 stored
  值，非 NULL），按 `symbols.id` 升序；同名同 container 不同 scheme/kind/
  lang 身份永不合并；不 join location/path、不按可导航性过滤，orphan/external/
  no-location 身份保留；无 `total`/`cursor`/`next_cursor`/位置字段/work 以外
  诊断字段。与同代启用默认 HTTP server 的 `GET /api/v1/symbols/name-qualified`
  成功及同代业务/query 错误 payload 逐字节一致（含 `Content-Length`/
  `Content-Type`/实际 `work` 与 `sqlite_vm_steps`）；非驻留/错 pin 使用
  retained service 既有 typed 409 `snapshot_mismatch` envelope（status/code
  相同，message 为 service 兼容差异，无 default/冷加载/回落）。
- **四态 outcome（绝不压平）**：仅对 `idx_symbols_name` 精确同名 cursor
  （`WHERE name=?1 ORDER BY name ASC,id ASC`）扫描同名 rows，按 stored
  `container` 精确字节比较过滤，硬扫描预算 4096 个同名 rows；无关名字不扫描/
  不计数：
  - `complete`：同名 cursor 读尽（实际扫描行数 <4096）；`entries` 至多 K 个
    精确匹配，可为空（仅当 `work.unqualified_container_rows==0` 时是真正完整
    无匹配，否则若 entries 为空则为 `missing_qualification_metadata`），或
    恰 K 个（无更多匹配）；可为 1..K；
  - `truncated`：观察到第 K+1 个精确匹配后立即停止，`entries` 为前 K 个，
    可证还有更多；即使第 K+1 匹配恰为第 4096 扫描行也优先 `truncated`；
  - `budget_exhausted`：独立同名扫描预算 4096 行先到且未观察到 K+1，`entries`
    为预算内已见精确匹配（可为空、可非空、可恰 K），是否还有更多未知；恰好
    4096 个同名 rows 时即使数据库没有第 4097 行也按生产判据
    `budget_exhausted`，不额外窥第 4097 行；第 4097 行 match 不扫描；绝不
    映射为 404/`complete`/`missing_qualification_metadata` 或新字段；
  - `missing_qualification_metadata`：同名 cursor 读尽（<4096）且无任何精确
    match，但至少一个同名 row 的 stored container 为 NULL/空；entries 必空，
    不是 complete/no-match，不做 name-only fallback；若有精确匹配返回，则仍
    返回精确 entries 并仅在 work 计入 `unqualified_container_rows`，不返回
    missing metadata。
- **work 八字段**：`algorithm = "sqlite_symbols_name_index_qualified_cursor"`、
  `scan_budget=4096`、`scanned_rows`、`matches_seen`（truncated 时含第 K+1
  匹配）、`unqualified_container_rows`、`entries_returned`、`cursor_probes=1`、
  `sqlite_vm_steps` 原样共享输出，不二次计数、不伪造。`sqlite_vm_steps` 为
  该次有界 statement 的实际 SQLite VM step 数：同一版本同一快照同查询可重复
  对拍（含 retained 与 enabled standalone HTTP 字节一致性及与库页一致），不把
  不确定的 SQLite VM step 数当作跨 SQLite 版本恒等常量；有界性由
  `idx_symbols_name` equality cursor（测试核验 `EXPLAIN QUERY PLAN` 使用
  `idx_symbols_name` 且无临时 B-tree）、`scanned_rows<=4096`、
  `cursor_probes=1` 与固定 SQL 保证。
- **库 typed 错误映射**：`InvalidLimit`/`InvalidContainer`/
  `InvalidSymbolName` -> 400 `bad_request`；`SnapshotMismatch` -> 409
  `snapshot_mismatch`；`Storage` -> 500 `internal`（sanitized 通用消息，不
  泄露 SQL/内部路径/表名）。本适配复用共享 handler 与原
  `symbol_name_qualified_api_error` 映射；真实可达 500 由 retained 测试删除
  `symbols` 表后与同代启用默认 HTTP 逐字节 parity 验证，不伪造不可达 500
  状态。

## 准入、ownership 与 HEAD

- 选择发生在 admission 之前：有效 pinned selector 在 `PreparedRequest` 进入
  #188 bounded admission 前固定 selected generation pool ownership；覆盖排队、
  checkout、查询、序列化与 HTTP body 生命周期；default A→B 切换不改变已排队/
  已捕获的 A 请求（raw pin 必填，路由不存在隐式 default 请求）；旧 A held
  response 期间 B 可独立调度/读取。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：queue
  saturated/timeout/无空闲连接 -> 503 `busy` `retryable=true` +
  `retry-after: 1`；提取/缺空 pin/非驻留 pin 错误在 admission 前拒绝不排队；
  驻留 invalid `container`/`name`/`limit` 在共享 handler 内校验，真实排队，
  sole worker 被占用时持 gate 至 queue timeout 返回 503 `busy`（zero search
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
- 与默认 `GET /api/v1/symbols/name-qualified` 一致显式 `get(...).head(...)`：
  HEAD 返回 **405** `Allow: GET`、空 body，并在路由 handler 直接返回，零
  extraction/query/release/admission/DB 工作；POST/PUT/DELETE/PATCH/OPTIONS
  为 405。默认 standalone disabled 路由仍返回
  `409 symbol_name_qualified_unavailable`，禁用状态下 HEAD 仍 405 不穿透 GET；
  capabilities 默认禁用/显式启用状态、loopback/scan-row/outcome/limitation
  字段与旧 flags 保持不变。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments，
  不重建/新增 generation；Git fixture 工作树/`.git`/对象库指纹保持不变。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 未知/重复/畸形 percent/invalid UTF-8 query key/value | 400 | `bad_request` | 白名单校验先于 selector；未知参数不忽略 |
| 缺失/空 `snapshot_id` | 400 | `bad_request` | admission 前；不选 Default/不冷加载/不排队 |
| `snapshot_id` 纯空白/padded/带换行/`CURRENT`/旧/未知/非驻留 | 409 | `snapshot_mismatch` | raw 不 trim；admission 前且先于 limit/container/name；零 load/queue/execution |
| 驻留 pin 后 `container`/`name` 缺失/空/NUL/>4096 UTF-8 bytes | 400 | `bad_request` | 共享 handler；4096 合法；各自独立校验 |
| 驻留 pin 后 limit 0/>100/非 ASCII/签名/溢出/空白 | 400 | `bad_request` | 共享 handler；不 clamp；合法前导零按数值 |
| 成功 complete（含空且有 metadata/非空/恰 K）/truncated（K+1）/budget_exhausted（4096 同名先到）/missing_qualification_metadata（读尽无 exact 且有未限定） | 200 | — | 闭集七字段；与默认同代成功 payload 逐字节 parity |
| 默认 standalone 未用 `--symbol-name-qualified` | 409 | `symbol_name_qualified_unavailable` | 仅默认 router/CLI 不变；新 opt-in retained constructor 不影响 |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| 库 `Storage`/内部失败（如缺 `symbols` 表） | 500 | `internal` | sanitized，无 SQL/表名/路径；与启用默认 HTTP 逐字节 parity |
| worker 内部错误 | 500 | `internal` | sanitized，不泄漏 root/SQL/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；retained 复用
`api_error_response` 与原 typed error mapping。standalone 默认
`GET /api/v1/symbols/name-qualified` 行为/响应及 loopback gate 不变；retained
仅显式 opt-in 嵌入固定代选择与 ownership harness，不宣称默认 production
热切换、公开监听路径或部署，也不表示整个 #34 完成。

## 真实测试与范围

`crates/xref-server/tests/retained_http_symbols_name_qualified.rs`（6 项）：

- **真实 clean Git A/B/C + 真实 SCIP/C++/Java/Python 源身份 + 明确标注合成
  SQLite metadata + 独立 oracle/parity/四态**：真实 Git clean A/B/C 三个
  generation（构建后经真实 `import_scip` 各导入一个真实 SCIP 文档，再注入
  **明确标注为合成、非真实 Git 源、origin l1/key `qsyn_*`** 的 SQLite
  metadata）。真实 Git 源文件含 `src/c_scope.c`（C 函数及局部
  `shared_qualified` container `c_scope_func`）、随 A/B/C 变化的 C++ 类
  `WidgetA`→`WidgetB`/方法 `old_qual_name`→`new_qual_name`→
  `newer_qual_name`、`shared_qualified`→`shared_qualified_c` 及命名空间
  `qual_ns`/`ns_qualified`、Java `QualSample` 类/构造器/字段/方法及局部容器、
  Python `py_outer` 函数/局部及顶层未限定 `shared_qualified`；用独立 raw
  Git blob 简单扫描器按语言提取真实 `(lang,name,kind,container)` 集合并与
  SQLite `origin='tree-sitter'` 行集合精确对拍；真实 SCIP descriptor
  `cxx . . . ScipOuter#scip_sampled().` 导入后有真实 `scheme='scip'`、
  `container='ScipOuter'`、`name='scip_sampled'`、kind method、lang c 与
  exactly-one location 行，独立核对并查询对拍。合成 metadata 与 raw Git rows
  分开标注，断言除刻意同名真实跨容器的 `shared_qualified` 外 synthetic
  name 不在 raw Git 名字集合、synthetic container 标签非 raw rows；覆盖
  `shared_qualified` 真实+合成同名多 container、NULL/empty 未限定行、完全
  同名同 container 跨 C++/Java 两身份保留、真实/合成 external/orphan 无
  location 保留、dupq 10 身份+其他容器+未限定、rankq K1/20/99/100 与
  unqualified 计数、sevenq/eightq、missingq 仅 NULL/empty、NFC/NFD/大小写/
  空格/`+`/`%2B`/`%25`/`_`/`*`/`::`/`.`/`\`/ NBSP、4096-byte ASCII 与多字节
  container/name、跨代相同裸 id 700001 的 generation-specific 身份；独立
  raw SQLite `(name bytes,id)` 排序与 SQLite `ORDER BY name ASC,id ASC`
  对拍；独立 oracle 仅扫描同名 rows、按 exact container 字面字节过滤、
  NULL/empty 计数、4096 预算/K+1 与四态判定；每个 query 对拍 retained 与
  同代启用 standalone HTTP 的 exact bytes/Content-Length/Content-Type，并与
  同代 #118 `Searcher::symbol_name_qualified_top_k` 页逐字节（含实际 work 与
  `sqlite_vm_steps`）对拍；覆盖 dirty 工作树/CURRENT tombstone 不漂移、
  一次 form/percent 解码与 encoded key、default limit、no-write 指纹、history
  为零。
- **4095/4096/4097 预算边界 + K+1 第 4096 行/第 4097 未扫 + 大量无关名称 +
  no-hit/MissingQualificationMetadata/partial**：独立临时真实 Git seed +
  明确标注合成注入 SQLite metadata：`q_4095` 4095 rows（Other4095 4093、
  NULL 1、Tail4095 1）；`q_4096` 4096 rows（Other4096 4094、NULL 1、
  Tail4096 1）；`q_kplus` 4096 rows（前 5 与第 4096 行 `KPlusC`，中间 4090
  `OtherKPlus`）；`q_4097` 4097 rows（前 5 `Early4097`、中间 4090
  `Other4097`、第 4096/4097 行均 `Boundary4097`）；另 4200 个唯一无关名字
  `unrelated_0000..4199`。断言 raw SQLite 行数/行位置、`EXPLAIN QUERY PLAN`
  使用 `idx_symbols_name` 且无 `TEMP B-TREE`；`q_4095` Tail K1 为
  `complete` scanned=4095/unqualified=1、Nope 为 `missing_qualification_metadata`、
  Other K100 `truncated` scanned=101；`q_4096` Tail K1 与 Nope 均为
  `budget_exhausted`（即使无第 4097 行，且 Nope 不压成 missing/complete）；
  `q_kplus` K4/K5 在 K+1/第 4096 行观察第 5/6 匹配均 `truncated`（K5 scanned
  4096 matches_seen 6，预算截断优先），K6/K100 `budget_exhausted` entries=6；
  `q_4097` Early K4 `truncated` scanned=5，Early K5 `budget_exhausted`
  entries=5，Boundary K1/K2 `budget_exhausted` 只返回第 4096 行 1 条
  （第 4097 行未扫描、不误判 truncated），NoMatch4097 `budget_exhausted` 空，
  Other K100 `truncated` scanned=106；`unrelated_0000` 只扫描 1 行且
  `no_such_qualified_name` scanned=0 `complete`（大量无关名字不被扫描）；
  全部对拍 raw oracle/enabled standalone HTTP/同代库页（实际 work 与
  VM steps），指纹无写、history=0。
- **deadline/构造器/路由/严格 query/pin/HEAD/default disabled**：新 22 路由
  全部挂载（前 21 + name-qualified），未挂载默认/其它路由 404；旧 36 构造器
  （34 旧对 + #230 substring 对）对 name-qualified 全部 404；`_with_deadline(ZERO)`
  下 name-qualified 与所有无 deadline retained 路由 200，search 仍 typed 504
  且 slot/permit 回收；严格四参数白名单/重复/编码 key/未知/畸形 percent/
  UTF-8/截断 UTF-8/空 container/name/NUL/4097 字节各字段 400 parity；4096
  字节 ASCII 与多字节两字段合法边界及字面 `/`/`\` 200；5000 前导零 +20/100
  合法，0/101/溢出 400；缺/空 pin 400；padded/空白/换行/CURRENT/非驻留 pin
  409 先于 limit/container/name 且零 admission/load；HEAD 405+Allow GET 空
  body 零 admission、POST 等 405、HEAD 后 GET 不变；默认 disabled server GET
  409 `symbol_name_qualified_unavailable`、HEAD 仍 405、capabilities 禁用/
  启用状态及 qualified limits/loopback/scan-row/outcome/limitation 与旧
  prefix/location flags 不变；旧 `/api/v1/symbols` 回归；只读指纹不变。
- **真实 TCP admission/queue/timeout/queued RST/no-idle**：单 worker/单 queue
  slot：unknown/duplicate/malformed/missing/empty pin、非驻留 C+非法业务、
  空白 pin 不排队零 execution/zero load；驻留 A 空 container/空 name/limit0/
  limit101/NUL container/NUL name 真实排队后释放返回 400 并与默认同代精确
  字节 parity；有效固定 A 请求排队后 default A→B 切换仍返回 A oracle，A 不可
  release、saturation 503 busy/retry-after 1；checkout 占用时 A 503 no-idle
  且 B 可读、释放恢复；真实 TCP zero-linger 排队 RST 清理 waiter 零额外
  execution；零 search deadline + 150ms queue_timeout 服务中驻留 A 非法参数
  排队至 503 busy queue exceeded（非 504），释放后 400；有效请求 queue
  timeout 503 零额外 execution、B 正常、C 非驻留 409；history=0、只读指纹
  不变。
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
- 未声称生产热切换/部署/公开监听路径/自动 GC/大库全量检索/default 启用/
  其他新路由或新查询/排序/过滤/预算语义；合成 SQLite rows 明确标注非真实
  Git 源；既有默认 disabled `409 symbol_name_qualified_unavailable`、
  `--symbol-name-qualified` loopback gate、capabilities/OpenAPI/schema/索引
  格式与 #191-#230 既有行为未改；范围仅显式 opt-in retained 第 22 条
  `GET /api/v1/symbols/name-qualified` adapter。

复现：

```bash
cargo test --locked -p xref-server --test retained_http_symbols_name_qualified -- --test-threads=1
cargo test --locked -p xref-server --test symbol_name_qualified -- --nocapture
cargo test --locked -p xref-server --lib symbol_name_qualified_error_mapping -- --nocapture
cargo test --locked -p xref-cli --test symbol_name_qualified_serve -- --nocapture
cargo test --locked -p xref-index --test symbol_qualified -- --nocapture
```
