# Opt-in retained 固定代整文件单行字面查找 HTTP 适配（#218 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器，在既有十四条
retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`、
`GET /api/v1/file/blame`、`GET /api/v1/search`、`GET /api/v1/symbols`、
`GET /api/v1/files`、`GET /api/v1/tree`、`GET /api/v1/include`、
`GET /api/v1/file/symbols`、`GET /api/v1/xref/spans`、
`GET /api/v1/relationships`、`GET /api/v1/tree/descendants`）之外挂载既有
固定快照整文件单行字面查找 `GET /api/v1/file/find`：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(Arc<RetainedService>)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；file find 与
  其余无 deadline 路由不受该 deadline 影响）。
- `..._tree_descendants_file_find_router_with_deadline(Arc<RetainedService>, Duration)`：
  同一十五条路由，显式配置 search 执行期 deadline（用于对照/零 deadline
  注入）；file find 无搜索期限。

既有二十二个构造器（#191 file/xref、#194 +history-pages、#196 +refs、#198
+blame、#200 +search 默认/显式 deadline、#201 +symbols 默认/显式 deadline、
#203 +files 默认/显式 deadline、#206 +tree 默认/显式 deadline、#208 +include
默认/显式 deadline、#210 +file_symbols 默认/显式 deadline、#212 +xref_spans
默认/显式 deadline、#214 +relationships 默认/显式 deadline、#216
+tree/descendants 默认/显式 deadline）保持原路径集不变（`file/find` 仍 404），
默认/显式 search deadline 语义兼容；不修改默认 `serve()`、`AppState`、默认
Router、`/api/v1/context` 接入、CLI/MCP/Web、OpenAPI/公开 schema、索引格式、
`Searcher::file_literal_find` 语义/预算、其它路由行为、热管理/GC/自动激活，
也不新增跨文件搜索、regex/glob、total/cursor/snippet、二次读取、重排序、
坐标重算、预算 override、搜索期限、管理/部署 API 或任何其它路由。
新 retained constructor 是显式嵌入 opt-in，不改变 standalone 默认 serve
路由或 CLI/MCP/Web 政策。

## 选择、固定代与语义复用

- 薄 facade 复用既有 `V1FileFind`、`ApiQuery`、`RawQuery`、
  `validate_file_find_query_parameters`、`parse_file_find_limit`、
  `v1_file_find_in`、`Searcher::file_literal_find`、`file_literal_api_error`
  与显式 `HEAD` 405 handler；无第二套匹配、UTF-16 行/列坐标、预算或 work
  计数实现。retained service 侧 `file_find_json` 在 admission 前捕获固定
  generation pool ownership，单次 `execute_prepared` 执行，`RetainedResponse`
  ownership guard 沿完整 service harness 进入响应 body stream。
- **raw 非空 pin required（不 trim）**：`snapshot_id` 必须原始解码后非空；
  缺失/空 -> typed 400 `bad_request`（固定 message 同默认 enabled handler），
  在任何 admission/default capture 之前返回，绝不捕获默认代。任意非空值
  （包括纯空白、前后空白包裹、padded 驻留 A、`CURRENT`/未知/其他代/穿越
  pin）按字节原样 `Pinned` 选择，未驻留即 typed 409 `snapshot_mismatch`，
  绝不 trim/回落 default/CURRENT/冷加载/读工作树。与 `#214` relationships
  trim 契约及 `#217` blame Rust-trim 契约不同。
- **优先级**：严格 raw query 白名单与一次解码（只允许 `snapshot_id`/`path`/
  `needle`/`limit`；未知/编码 key、重复 decoded key 含编码变体、畸形
  percent、非法/截断 UTF-8）typed 400 先于 pin；缺失/空 pin 400 先于
  admission/default capture；有效非空错/非驻留 pin 409 先于 path/needle/limit
  业务校验；正确驻留 pin 后的 limit/path/needle/not_found/content 错误在共享
  `v1_file_find_in` handler 内执行（共享 handler 映射），因此会在 bounded
  admission/worker 内真实排队。`limit` 省略默认 20、严格 ASCII 十进制
  `1..=200` 不 clamp（前导零合法，空/符号/小数/非数字/0/201/溢出 400）；
  `path`/`needle` 必填，单行 literal（path 为严格 normalized repo-relative
  `<=4096` UTF-8 bytes，无 NUL/control/backslash/冒号/绝对/空段/`.`/`..`；
  needle 非空 `<=4096` UTF-8 bytes 无 NUL/CR/LF），大小写敏感，不 trim、
  不做 Unicode 归一化、glob/regex 或二次 decode；预算固定 8 MiB 源字节
  （`MAX_FILE_LITERAL_SCAN_BYTES=8388608`），不接受任何 client 参数覆盖。
- **成功响应**：原样透出闭集七字段 `{snapshot_id,path,needle,limit,entries,
  outcome,work}`；每条 entry 原六字段 0-based half-open `{line,character,
  end_line,end_character,byte_start,byte_end}`（仅 `\n` 换行、CRLF 的 `\r`
  留在前一行、裸 CR 是普通字符、UTF-16 code-unit 列、同一行、重叠匹配保留、
  `byte_start` 升序）；`outcome` 保留 `complete` / `truncated`（观察到 K+1
  个匹配，无 total）/ `budget_exhausted`（8 MiB 逻辑源预算先于 EOF/K+1
  耗尽，空 entries 不表示无匹配）三态不压平；`work` 原八字段
  `{algorithm,scan_budget_bytes,bytes_read,bytes_scanned,files_read,
  files_scanned,matches_seen,entries_returned}` 原样透出实际查询期计数；
  `bytes_read` 是实际校验的完整 UTF-8 内容前缀逻辑字节数（跨预算多字节字符
  回退到最后完整字符），不宣称 OS 物理 I/O 或全扫描。与同代启用默认 HTTP
  server 的 `GET /api/v1/file/find` 成功及正确 pin 业务/query 错误 payload
  逐字节一致；非驻留/错 pin 使用 retained service 现有 typed 409
  `snapshot_mismatch` envelope（status/code 相同，message 为 service 兼容
  差异，无 default/冷加载/回落）。

## 准入、ownership 与 HEAD

- 选择发生在 admission 之前：raw non-empty pinned selector 在
  `PreparedRequest` 进入 #188 bounded admission 前固定 selected generation
  pool ownership；覆盖排队、checkout、内容读取、序列化与 HTTP body 生命周期；
  default A→B 切换不改变已排队/已捕获的 A 请求，旧 A held response 期间 B
  可独立调度/读取。
- 复用 per-generation `SearcherPool` checkout/容量与有界 admission：
  queue saturated/timeout/无空闲连接 -> 503 `busy` `retryable=true` +
  `retry-after: 1`；unknown/empty pin 400、非驻留 pin+非法 limit 409 均在
  admission 前拒绝不排队；驻留 pin+非法 limit 真实进入队列，sole worker
  持有时排队（零 search deadline 构造器不导致 504），queue timeout 后返回
  503 `busy`，释放 worker 后同一非法输入返回 typed 400。客户端 queued 阶段
  真实 TCP zero-linger RST 清理 waiter 计入 `queue_cancelled_total` 且不启动
  blocking work；排队超过 `queue_timeout` 返回 503 `busy` 且不增加
  execution。
- `RetainedResponse` ownership guard 存于 response body stream 内：正常完整
  drain、直接 Router 未 poll Response drop、真实 TCP zero-linger RST 均只在
  body/guard drop 时释放；A body 持有时 B 可读、A 不能 `release_resident`
  （`PoolStillReferenced`）、C `pin_generation` 容量拒绝；drain/RST/drop 后
  释放、A 可 release、C 可加载。
- 显式 `HEAD /api/v1/file/find` -> 405 + `Allow: GET` + 空 body，不提取
  query、不查询内容、不启动 admission/worker/lease，不改变 capacity 或已有
  ownership 状态；POST/PUT/DELETE/PATCH/OPTIONS 为 405。未挂载路径（旧
  22 构造器 `file/find`、任何构造器 context/health 等）404。
- 只读：不写 `CURRENT`、manifest、content packs、SQLite 主文件或 segments，
  不重建/新增 generation；Git fixture 工作树/`.git`/对象库指纹保持不变；
  不创建 history session（active/pending=0）。

## typed error 映射/兼容差异

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 白名单/畸形 percent/非法 UTF-8/重复 decoded key/未知参数（含 budget/regex/cursor/total/snippet/offset） | 400 | `bad_request` | 一次解码不写回；在 pin/业务之前；同默认 enabled |
| 缺失/空 `snapshot_id` | 400 | `bad_request` | 在 admission/default capture 之前，固定 message |
| 非空空白/padded/错/未知/未驻留/`CURRENT`/穿越 pin | 409 | `snapshot_mismatch` | raw 不 trim；先于 limit/path/needle；不冷加载/回落 |
| 正确 raw pin 后非法 `limit`/`path`/`needle` | 400 | `bad_request` | 共享 handler 内，经 admission/worker；同默认 enabled |
| 合法 path 但 deleted/缺失/capture-skipped 文件 | 404 | `not_found` | 同默认 enabled；与 loadable content 错误区分 |
| 已捕获但 binary（前 8 KiB NUL）/非法 UTF-8/pack range 不可用 | 409 | `file_content_unavailable` | 固定脱敏 message（无源码/路径/SQL/本地目录）；不伪装空结果 |
| 无空闲连接/队列满/超时 | 503 | `busy` | `retryable=true` + `retry-after: 1` |
| worker/序列化/panic/内部错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |

standalone 默认 `GET /api/v1/file/find` 行为/预算/schema/capabilities 不变；
retained 仅显式 opt-in 嵌入固定代选择与 ownership harness，不宣称默认
production 热切换或部署。

## 真实测试与范围

`crates/xref-server/tests/retained_http_file_find.rs`（6 项）：

- **固定 Git A/B/C + 独立 raw blob/UTF-16 oracle/路由/parity/pin**：真实
  Git A/B/C 固定不同文件 bytes（CURRENT B/C + live 脏工作树/untracked 不污染
  A/B；CURRENT 临时 tombstone 仍固定）+ 独立 `git cat-file blob` 原始字节与
  独立 UTF-16 行/列/byte 坐标/重叠匹配/K+1 lookahead/work 计数模拟 oracle
  逐字段对拍全部响应；覆盖重叠 needle、CRLF/裸 CR/SMP/末尾无 LF、NFC/NFD
  字面及互不匹配别名、长文件 >5000 行、空/no-hit、K=1/20/200 与恰好
  K/K+1、前导零 limit、大小写敏感、path/needle 不 trim、4096/4097 bytes
  ASCII/Unicode path/needle、中文/space/+/`%2B` 相邻路径 raw 一次 decode 与
  双编码负控、literal needle 一次 decode 与双编码负控、编码 key 正控、
  同代默认 HTTP 成功及 whitelist/query/missing pin/invalid limit/path/needle/
  not_found/capture-skip 404 错误逐字节 parity；raw pin no-trim、缺失/空 400、
  纯空白/padded/错/未知/CURRENT/穿越/非驻留 409 先于非法业务且零
  admission/queue/execution/load、extraction 400 优先、default A→B 后 padded
  A pin 409 而精确 A/B 仍与各自默认 server parity；显式 HEAD 405/Allow GET/
  空 body 在有效/畸形/缺失/错 pin/4097 path 下零 extraction/query/lease/
  admission 且 GET 后不变、其他方法 405；旧 22 构造器 `file/find` 404、新
  15 路由挂载且 context/health 404；CURRENT/manifest/主文件/pack/repo 指纹
  不变、history sessions/pending=0。
- **deadline/构造器兼容/no-default**：默认与显式 deadline 构造器 file_find
  200 且逐字节 parity/oracle；`_with_deadline(ZERO)` 下 files/symbols/tree/
  include/file_symbols/xref_spans/relationships/tree_descendants/file_find
  全部 200 parity，search 仍 typed 504 `search_deadline_exceeded` 且
  slot/permit/checkout 回收，file_find 仍 200；旧 search/relationships/
  tree_descendants 零 deadline 构造器 file_find 404；无 default service 仅
  驻留 A：缺失/空 pin 400 含 snapshot_id、纯空白与 padded A/未知 pin 409、
  零 admission/execution/load、default_generation=None，显式 A pin 200
  同代 parity，未知 pin 409 零 load，history=0。
- **admission/queue/timeout/queued RST/no-idle**：真实 TCP 单 worker 阻塞、
  queue slot free：unknown/empty pin 400 与非驻留 pin+非法 limit 409 不排队
  零 execution；驻留 A+非法 limit 真实排队后释放返回 400；有效固定 A 排队
  后 default A→B 切换、A 不可 release（PoolStillReferenced），释放 worker
  后排队请求仍返回 A oracle，B 正常；saturation 503 busy/retry-after 1；
  checkout 占用时 A 503 no-idle 且 B 可读、释放恢复；真实 TCP zero-linger
  排队 RST 清理 waiter 零额外 execution；零 search deadline + 150ms
  queue_timeout 服务中驻留 A+非法 limit 排队至 503 busy（非 504），释放后
  400 与默认同代字节 parity；有效请求 queue timeout 503 零额外 execution、
  B 正常；history=0、只读指纹不变。
- **body gate/HEAD/direct drop/RST ownership**：确定性 middleware gate 卡住
  首帧（不依赖 socket buffer/大 payload）；gate 时 admission idle、default
  A→B 后 B 可读、A release PoolStillReferenced、C pin CapacityExceeded；
  HEAD 405 不增 execution/queue 且仍持有 A；normal drain 字节一致并释放 A、
  加载 C 读取；直接 Router 未 poll Response drop 释放 A、C 可读；zero-linger
  RST 命中 gate 释放 A、C 可读；history pending/active=0、只读指纹不变。
- **真实 loadable content 错误脱敏**：真实 Git 构建后、pool 加载前在 pack
  range 等长注入 NUL/0xFF 使 binary/invalid UTF-8 仍可 load；service 与
  默认 HTTP pool 加载后仅更新 SQLite `files.content_pack` 指向不存在 pack
  产生真实 query-time `ContentMissing`；三类 loadable 错误均与默认同代逐
  字节 parity 为 409 `file_content_unavailable`、固定区分原因且脱敏（不含
  probe/path/SELECT/content_pack/本地 root/index）；Git 捕获跳过的 binary/
  invalid UTF-8 文件为 404 `not_found` 与 loadable 409 区分；正常/空文件
  200 oracle parity、CURRENT/主文件/repo 指纹不变、history=0。
- **真实 8 MiB 预算状态**：真实 Git+large capture 生成恰好 8 MiB 文件与
  8 MiB+12 字节文件（跨预算截断 2-byte é 字符），raw Git blob oracle/同代
  默认 HTTP 字节 parity：恰好 8 MiB 完整 EOF `complete`（tail/head/absent、
  精确 `bytes_read/bytes_scanned=8388608`、K=1 complete）；超预算空
  `budget_exhausted`（`bytes_read/bytes_scanned=8388607`、空 entries 不表示
  无匹配）、前缀非空 partial、预算外 tail 不可见、预算内 K+1 优先
  `truncated`、单匹配 limit1 仍 budget_exhausted；client `budget` override
  400；CURRENT/index/repo 指纹不变、history=0。
- 未声称生产热切换/部署/自动 GC/其他新路由或跨文件/regex/total/cursor/
  snippet/二次读取/重排序/预算 override/搜索期限语义；既有默认 serve/
  context/CLI/MCP/Web/OpenAPI/#217 schema/索引格式与 #154/#156 既有行为
  未改；范围仅显式 opt-in retained `GET /api/v1/file/find` adapter。
