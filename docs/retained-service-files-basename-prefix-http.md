# Opt-in retained 固定代 basename-prefix Top-K HTTP 适配（#224 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在 #222 的十七
条 retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`、`GET /api/v1/tree/descendants`、
`GET /api/v1/file/find`、`GET /api/v1/files/prefix`、
`GET /api/v1/files/basename`）之外，挂载既有固定快照字面末级
basename-prefix Top-K 路由 `GET /api/v1/files/basename-prefix`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；files
  basename-prefix 与其余无 deadline 路由不受该 deadline 影响）。
- `..._files_basename_files_basename_prefix_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十八条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；files basename-prefix 无搜索期限。

既有二十八构造器（#191 file/xref 至 #222 files/basename 的各默认/显式
deadline 构造器）保持原路径集不变（`files/basename-prefix` 仍 404），
默认/显式 search deadline 语义兼容；不修改默认 `serve()`、`AppState`、默认
Router、`/api/v1/context` 接入、CLI/MCP/Web、OpenAPI/公开 schema、索引格式、
搜索 deadline、管理/GC/部署、`validate_files_basename_prefix_query_parameters`/
`V1FilesBasenamePrefix`/`v1_files_basename_prefix_in`/
`Searcher::file_basename_prefix_top_k`/`basename_prefix_api_error` 语义，也不
扩展 #74 `files/prefix` 或改变 #222 精确 basename 语义，不新增其他路由。新
retained constructor 是显式嵌入 opt-in，不改变 standalone 默认 serve/CLI/
MCP/Web 政策。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `validate_files_basename_prefix_query_parameters`、
  `ApiQuery<V1FilesBasenamePrefix>`、`v1_files_basename_prefix_in`、
  `Searcher::file_basename_prefix_top_k`、`basename_prefix_api_error` 与
  `owned_json_response`；无第二套查询、扫描、排序、过滤或预算。retained
  service 侧 `files_basename_prefix_json` 在 admission 前捕获固定 generation
  pool ownership，单次 `execute_prepared` 执行，`RetainedResponse` ownership
  guard 沿响应 body stream 完整生命周期。
- **Query 严格三参数白名单**：仅 `snapshot_id`、`prefix`、`limit`；一次 form
  decode，不写回二次 decode；未知 key、重复 decoded key（含 urlencoded 等价
  拼写）、畸形 percent-encoding、非法 UTF-8 均先于 selector 400
  `bad_request`。未知参数不忽略。
- **raw pin 必填非空不 trim**：`snapshot_id` 缺失或显式空字符串在 admission
  前 400 `bad_request`，不选择 `Default`、不冷加载、不排队/执行。非空 raw
  pin 按原始字节字面 `Pinned` 选择：纯空白、前后空白/padded、`CURRENT`、
  穿越/未知/非驻留 pin 均不匹配。非驻留 pin 在业务 `limit`/`prefix` 校验
  之前 409 `snapshot_mismatch`，且零 admission/queue/execution/load；绝不
  回落 default/CURRENT/冷加载。该路由没有 Default 选择器；无 default 的
  service 也要求显式有效 pin。
- **驻留后共享 handler**：`limit` 严格 ASCII 十进制 `1..=100`，缺省 20，
  合法前导零（如 `000100`）按数值 100 行为，不 clamp；空、0、101、`-1`、
  `+1`、`%2B1`、小数、非数字、全角数字、溢出、空白等 400 `bad_request`。
  `prefix` 是字面末级 basename 的前缀（只匹配最后一段 basename 的 UTF-8
  字节 `starts_with`，绝不匹配父目录名）：缺失/空、`/` 或 `\` 路径分隔符、
  NUL、超过 4096 UTF-8 bytes 拒绝（400）；4096 bytes（ASCII 与多字节）合法
  边界并正常返回 200（无命中时 `files=[]`/`truncated=false`）。大小写、
  NFC/NFD raw byte 拼写、前后空格、`+`、literal `%`/`%2B`/`_`/`*` 保持实际
  库语义，不做 Unicode 归一化或 glob/regex 解释。`prefix` 不修改 #74
  `/api/v1/files/prefix`（全路径前缀 cursor）或 #222 `/api/v1/files/basename`
  （精确 basename）。
- **库 typed 错误映射**：`InvalidLimit`/`InvalidPrefix` -> 400
  `bad_request`；`SnapshotMismatch` -> 409 `snapshot_mismatch`；
  `MissingMetadata` -> 500 `internal`（绝不是 400 或 no-hit）。本适配只复用
  共享 handler 与原错误映射；测试不伪造/破坏生产 metadata 去制造
  `MissingMetadata`，仅由既有 #89 library/default 测试与共享 handler 路径
  保证类别映射，retained 测试验证可达的 400/409 与默认同代 parity。
- **成功响应闭集**：恰好五个顶层字段 `snapshot_id`、`prefix`、`limit`、
  `files`、`truncated`；`files` 每项恰好四个字段 `path`、`lang`、`size`、
  `mtime`（来自 immutable snapshot 捕获元数据，不是 live worktree 大小/
  mtime）；**排序先按末级 basename 的 UTF-8 字节升序，再按完整路径 UTF-8
  字节升序**（不是 #222 仅完整路径序，也不是 #74 cursor 路径序）；`truncated`
  当且仅当存在第 `K+1` 个 exact-name-prefix candidate（可跨下一个匹配
  basename key，lookahead 一行决定）；不增加 `total`/`cursor`/`complete`/
  `work`/`next_*`/`file_id`/`doc_id`。与同代启用默认 HTTP server 的
  `GET /api/v1/files/basename-prefix` 成功及同代业务/query 错误 payload 逐
  字节一致；非驻留/错 pin 使用 retained service 既有 typed 409
  `snapshot_mismatch` envelope（status/code 相同，message 为 service 兼容
  差异，无 default/冷加载/回落）。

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
- 与默认 `/api/v1/files/basename-prefix` 一致显式 `get(...).head(...)`：
  HEAD 返回 **405** `Allow: GET`、空 body，并在路由 handler 直接返回，零
  extraction/query/release/admission/load；POST/PUT/DELETE/PATCH/OPTIONS
  为 405。未挂载路径（旧 28 构造器 `files/basename-prefix`、任何构造器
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
| 驻留 pin 后 prefix 缺失/空/separator/NUL/>4096 UTF-8 bytes | 400 | `bad_request` | 共享 handler；4096 bytes 合法边界 |
| 成功（含空/nohit、K/K+1 跨 key/桶、1/20/100、4096 baseline、loadable scale） | 200 | — | 闭集五字段；与默认同代成功 payload 逐字节 parity |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| 库内部 `MissingMetadata`/序列化/panic | 500 | `internal` | sanitized；不伪造 metadata 触发，复用共享映射 |
| worker 内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

错误正文保持既有闭集 `{error, code, retryable}`；retained 复用
`api_error_response` 与原 typed error mapping。standalone 默认
`GET /api/v1/files/basename-prefix` 行为/响应不变；retained 仅显式 opt-in
嵌入固定代选择与 ownership harness，不宣称默认 production 热切换或部署。

## 真实测试与范围

`crates/xref-server/tests/retained_http_files_basename_prefix.rs`（5 项）：

- **固定 Git A/B/C + 独立 SQLite/Git tree oracle/路由/parity/query**：真实
  Git A/B/C clean commit（每次 commit 后 `git status --porcelain` 为空并校验
  manifest `source_revision.commit`；`core.precomposeunicode=false`）固定
  不同路径集合与内容（B 删除 `b/dup.c`、修改 `a/dup.c`/`z/alpha.c`/special
  等、新增；C 新增/修改；CURRENT C、live dirty `a/dup.c` 与 untracked
  `dirty_untracked/dup.c` 不污染捕获元数据且 A/B/C `size` 均与 dirty worktree
  不同）+ 独立 raw `git ls-tree -r --name-only -z <commit>` 路径（按最终
  basename UTF-8 字节升序再完整路径 UTF-8 字节升序独立过滤 starts_with 排序）
  + 独立 SQLite `files(path,lang,size,mtime)` capture 元数据 oracle，逐字段
  对拍全部成功响应与默认同代 TCP HTTP 字节/content-length/content-type
  parity；覆盖 z/alpha.c 与 a/alphabet.c 故意反完整路径序（alpha.c 在前）、
  dup.c 多目录 bucket + dup_extra.c 跨 key K=1/2/3/4、m101.c 101 行同
  basename bucket K=1/100 与 m101_extra.c、cross.c 3 行 bucket + 
  cross_extra.c 跨 key 恰 K=1/2/3/4、e20/e100/one/missing/nohit、中文/
  space/首尾 space 字面（不 trim；leading space 200 no-hit）/`+`/literal `%`/
  `%2B`/`_`/`*`/NFC/NFD raw byte 精确、`srcdir` 父目录
  不匹配、一次 decode raw URL 与 `a+b`/`a%2Bb`、encoded key 与双编码负控、
  4096 ASCII/多字节合法边界及 4097 拒绝；严格三参数白名单未知/重复/畸形/
  非法 UTF-8 400 与默认字节 parity；missing/empty pin admission 前 400；
  非驻留/空白/padded/CURRENT/未知 pin 在业务校验前 409 且零 admission/
  queue/load；驻留后 bad limit/prefix 400 parity；HEAD 显式 405 Allow GET
  空 body 零 admission/queue/load；POST/PUT/DELETE/PATCH/OPTIONS 405；旧 28
  构造器 `files/basename-prefix` 404、新 18 路由挂载（含 #222 basename、
  #219 prefix 与其它既有）且 context/health/file/history/status 404；
  CURRENT/manifest/主文件/pack/repo 指纹不变、history=0。
- **deadline/构造器兼容**：默认与显式 deadline files/basename-prefix 200 且
  逐字节 parity/oracle；`_with_deadline(ZERO)` 下 files/basename-prefix 与
  files/basename/files/symbols/tree/include/file_symbols/xref_spans/
  relationships/tree_descendants/file_find/files_prefix 全部 200 parity，
  search 仍 typed 504 `search_deadline_exceeded` 且 slot/permit/checkout
  回收，files/basename-prefix 仍 200；旧 search/relationships/
  tree_descendants/file_find/files_prefix/files_basename 零 deadline 构造器
  `files/basename-prefix` 404；无 default service 缺/空 pin 400 且坏 pin
  409，零 admission/load，显式驻留 pin 200 与默认字节 parity、原样返回且
  不产生 default。
- **admission/queue/timeout/queued RST/no-idle**：真实 TCP 单 worker/单 queue
  slot：unknown/duplicate/malformed/missing/empty pin、非驻留 C pin+非法
  business、空白 pin 不排队零 execution/zero load；驻留 A 坏 limit/坏 prefix
  真实排队后释放返回 400 并与默认同代字节 parity；有效固定 A 请求排队后
  default A→B 切换仍返回 A oracle、A 不可 release、saturation 503 busy/
  retry-after 1；checkout 占用时 A 503 no-idle 且 B 可读、释放恢复；真实
  TCP zero-linger 排队 RST 清理 waiter 零额外 execution；零 search deadline
  + 150ms queue_timeout 服务中驻留 A 坏 limit 排队至 503 busy（非 504），
  释放后 400，有效请求 queue timeout 503 零额外 execution、B 正常；
  history=0、只读指纹不变。
- **body gate/HEAD/direct drop/RST ownership**：确定性 middleware gate 卡住
  首帧；gate 时 admission idle、default A→B 后 B 可读、A release
  PoolStillReferenced、C pin CapacityExceeded；HEAD 显式 405/Allow GET/
  空 body 且零 extraction/query/release/admission（held GET 仍持 A）；normal
  drain 字节一致释放 A、加载 C 读取；独立直接 Router 未 poll Response drop
  释放 A、C 可读；zero-linger RST 命中 gate 释放 A、C 可读；history
  pending/active=0、只读指纹不变。
- **真实 HTTP 100k scale/loadable metadata**：真实 Git 小仓库种子索引 +
  SQLite transaction 注入 100,000 条 `content_length=0` 合法可加载 `files`
  元数据行（101 `many.c` + 2 `many_extra.c` + 100 `hundred.c` + 3 `mid.c` +
  1 `mid_extra.c` + 99,793 unrelated；另有真实索引 seed 行），通过真实
  retained/default TCP HTTP 查询 `many.c`/`many`/`many_extra`/`many_extra.c`/
  `mid`（K=2/3/4 跨 key lookahead）/`mid.c`/`hundred`/`hundred.c`/`missing`
  （limit 缺省/1/前导零 20/99/100 与 K+1 lookahead）逐字段对拍 SQLite/
  两级排序 oracle 并与默认同代字节 parity。该规模 fixture 明确是 synthetic metadata
  （loadable SQLite rows），不宣称全量 Git 树；#89 library 的 10k/100k
  unrelated keys lower-bound 对数 seek 与 `matching_keys_visited`/
  `candidate_entries_accessed <= K+1` 由 `crates/xref-index/src/tree_index.rs`
  与 `crates/xref-index/tests/tree_index.rs` 既有 `basename_prefix` 测试复跑
  验证。CURRENT/index/repo 指纹不变、history=0。
- 未声称生产热切换/部署/自动 GC/其他新路由或新查询/扫描/排序/过滤/预算
  语义；`MissingMetadata` 未通过破坏 metadata 伪造触发（仅共享 handler
  映射与既有 #89/default 测试）；既有默认 serve/context/CLI/MCP/Web/
  OpenAPI/schema/索引格式与 #74/#87/#89/#90/#222 既有行为未改；范围仅
  显式 opt-in retained `GET /api/v1/files/basename-prefix` adapter。
