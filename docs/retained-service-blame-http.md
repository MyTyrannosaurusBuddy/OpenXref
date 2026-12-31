# Opt-in retained 固定代单文件 blame HTTP 适配（#198 / #34）

`crates/xref-server/src/retained_http.rs` 新增显式库构造器
`retained_file_xref_history_refs_blame_router(Arc<RetainedService>)`，在既有
四条 retained 读路由（`GET /api/v1/file`、`GET /api/v1/xref`、
`GET /api/v1/file/history/pages`、`GET /api/v1/refs`）之外挂载既有
`GET /api/v1/file/blame`（#78）。既有
`retained_file_xref_router` / `retained_file_xref_history_router` /
`retained_file_xref_history_refs_router` 保持原路径集不变（`blame` 仍
404）。不修改默认 `serve()`、`AppState`、默认 Router、CLI/MCP/Web、
OpenAPI/公开 schema、索引格式或 Git blame 库；不新增管理接口、目录历史、
diff、GC 或部署。

## 选择、固定代与语义复用

- 薄 adapter 复用既有 `validate_blame_query_parameters`、
  `ApiQuery<V1FileBlame>`、`v1_file_blame_in`、`FileBlameOptions::default()`
  与 `pinned_file_blame_for_snapshot` / `git blame --line-porcelain -L ...`
  底层实现与错误映射；未新造 Git 查询、cursor、分页、source revision 或
  公开 schema。
- `snapshot_id` 必选且必须非空：缺失/空/空白-only 在 admission 前返回与默认
  handler 相同的 400 `bad_request`（`snapshot_id is required for
  /api/v1/file/blame and must be non-empty`）。**严格 pin**：非空 pin 按
  一次解码后的字节原样作为 `Pinned` 选择器，只选择已驻留固定代；不 trim、
  不 cold-load、不回落默认代、不读 `CURRENT`。`CURRENT`/穿越/未知/非驻留
  或前后包空白 pin 返回 409 `snapshot_mismatch`（message 为 retained service
  格式，与默认 loaded snapshot message 有兼容差异）。
- **默认 trim 兼容差异**：既有默认 `v1_file_blame_in` 会对 `snapshot_id`
  做 `trim()` 后匹配；该行为不被偷偷扩展到 retained——retained 对
  `" <gen> "` 等非空空白包裹 pin 严格拒绝 409，默认单快照路由仍可能返回
  200。默认 handler 本身语义不改。
- 查询仍保持既有严格规则：只接受 `snapshot_id`、`path`、`start_line`、
  `end_line`，缺失/畸形/负数/重复已知参数、未知预算/`repo`/`root`/
  `commit`/未来参数、malformed percent/UTF-8 均为 400，参数名/值只做一次
  strict percent+UTF-8 校验；path 为规范化 repo-relative literal 路径，
  `+`/空格/中文/literal `%` 一次解码、不二次解码；`start_line`/`end_line`
  为 1-based 闭区间，固定预算 200 行 / 256 KiB / 5000ms（`timeout_ms` 是
  Git 子进程选项，不是 HTTP SLO），不提供 cursor/分页。
- 授权仓库 root 始终来自 `RetainedService::new` 的固定 `repo_root`（非空
  配置），recorded commit 始终来自所选 immutable generation manifest 的
  `source_revision`；请求不能选择 repo/root/revision，也不读 `CURRENT`。
  因此默认 handler 中“未配置 root 且 manifest 无 root → 409”分支在 retained
  中不可达（service 构造要求非空固定 root）；缺 root 语义改由非 Git/不可用
  service root typed 409 覆盖。`dirty`/`unknown`/legacy 缺 `source_revision`/
  非 Git snapshot 的 `recorded_commit` 解析仍由既有 library 返回 typed
  `snapshot_revision_unavailable`。
- 成功响应复用 `owned_json_response`（16 KiB 分块 streaming + 既有
  `Content-Length`，与默认 blame / #191 / #196 相同，不使用 #194 history
  chunked framing），字段/顺序/原始 16 个顶层字段、每行 4 字段
  `line_number`/`commit`/`source_path`/`original_line`、`complete`/
  `truncated`/`shallow`/`incomplete_reasons`/`output_bytes`/
  `moves_copies_followed`/`attribution_note` 保持原样；不暴露源码、作者、
  commit message、cursor 或 root。

## 准入、body ownership 与只读

- 选择发生在 admission 之前：`PreparedRequest` 在进入 #188 bounded
  admission 前固定 selected generation pool ownership，覆盖排队、checkout、
  Git blame 执行、JSON 序列化与 HTTP body 生命周期；调用方在取得默认/驻留
  代后切换默认或释放其他代不会改变已入队/执行中的 pinned A 结果。
- 复用 per-generation `SearcherPool` checkout/容量、单 worker/有界队列、
  `NoIdleConnection → 503 busy` retryable + `retry-after: 1`（继承 #191
  opt-in 差异；默认单快照 route 为 500 `internal`）、queue saturated/timeout
  503 busy。refs/history session 机制不使用；blame 无分页/隐式 session。
- `RetainedResponse` ownership guard 存在 response body stream 内：正常完整
  drain、HEAD（默认 GET fallback；axum 剥离 body 后 guard drop）、真实 TCP
  zero-linger RST、直接 Router 未 poll Response drop/请求取消均只在 body/
  guard drop 时释放；A held 时 B 可读、A 不能 release、C 容量拒绝；drain/
  RST/cancel 后最后 holder 释放、A 可释放且 C 可 `pin_generation`/读取。
  错误与 partial 请求不泄漏 lease，`history_stats` active/pending 为 0。
- 只读：不写 `CURRENT`、manifest、content packs、主 SQLite DB 或 segments，
  Git 请求保持只读（不 fetch/checkout/写 index lock），授权工作树与
  `.git`/对象库指纹在 fixture 下保持不变；测试还以 CURRENT tombstone 验证
  请求路径不读取 CURRENT。

## HTTP 路由与 typed error 映射/兼容差异

- `GET /api/v1/file/blame` 注册为 axum `get()`，**没有显式 HEAD 405**：
  HEAD 按默认实际行为匹配 GET handler、运行同一只读处理并返回同 status/
  headers（`Content-Type`/`Content-Length`）与空 body；成功/错误均不是 405。
  POST/PUT/DELETE/PATCH 为 405；未挂载路径（health/search 等）仍 404。
- 错误正文保持既有闭集 `{error, code, retryable}`（仅 `busy` retryable=true
  且带 `retry-after: 1`）；所有 code 均属于既有 `error.schema.json` enum。

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| query/参数缺失或畸形、path/行区间/越 EOF/超 200 行 | 400 | `bad_request` | 与默认 blame 同 status/code/message/逐字节 parity |
| path/文件不存在 | 404 | `not_found` | 既有 library 错误原样保留 |
| pin 非驻留/非法/CURRENT/穿越/空白包裹 | 409 | `snapshot_mismatch` | 不 cold-load/不回落；message 为 retained 格式（兼容差异） |
| dirty/unknown/legacy 无 source_revision/非 Git snapshot | 409 | `snapshot_revision_unavailable` | 与默认同 status/code，不把 dirty/HEAD 当 recorded_commit |
| 非 Git/不可用授权 root | 409 | `history_repository_unavailable` | root 固定为 service 配置 |
| partialClone/promisor 或有效 `blame.*` 配置 | 409 | `history_repository_unsupported` | 不 fetch/不改仓库/index |
| recorded commit/tree/object 缺失 | 409 | `history_object_missing` | typed 缺失，不 fallback/重建 |
| Git 版本不支持 | 500 | `history_git_unsupported` | 保留既有 code（不由 HTTP retried/改为 409） |
| `UnsupportedConfiguration` 以外的内部配置/解析错误 | 500 | `internal` | sanitized，不泄漏 root/内部路径 |
| 无空闲连接、队列满/超时 | 503 | `busy` | retryable=true + `retry-after: 1`；no-idle 503 vs 默认 500 继承 #191 |
| 默认/未初始化默认代 | 400（blame 必填 pin） | `bad_request` | retained 不把缺失 pin 当默认代请求 |

HEAD 的默认 GET fallback 与 `owned_json_response` body guard 已在真实 TCP
测试中验证；默认 `serve()`/单快照 blame 行为、OpenAPI/公开 schema 与索引
格式未改；本票仅既有 blame 路由 opt-in 适配，不宣称生产热切换或全路由支持。

## 真实测试与范围

`crates/xref-server/tests/retained_http_file_blame.rs`（3 项，真实 Git
A/B/C 固定 commit、dirty/untracked 尾部、独立 raw `git blame
--line-porcelain -L ... <recorded_commit> -- <path>` oracle、单代默认 HTTP
同代逐字节 parity、real TCP、确定性 queue/checkout/body gate、zero-linger
RST、CURRENT tombstone 与 index/Git 指纹）：

- 固定代/oracle/查询/HEAD/路由：路径 `src/中文 空格+100%.c` 与 250 行
  `src/long.txt`；A/B/C 单行、多行、跨变更、200 行边界响应逐字段与 raw
  Git oracle 对拍（commit/line_number/source_path/original_line）并与默认
  单代 HTTP 逐字节一致（含 `max_lines=200`/`max_output_bytes=262144`/
  `timeout_ms=5000`、无源码/作者/commit message/cursor 泄漏）；literal
  `+`/`%`/中文/空格一次解码正反控、200 行完全返回、缺失/空/空白 pin 400
  parity、padded pin retained 409 vs 默认 trim 200 兼容差异、非法/非驻留
  pin 零 admission/load、重复/未知/预算/root/repo/commit/unknown 参数、
  malformed percent/UTF-8、坏 path/range/EOF/超 200/反向/0 行 parity、GET
  fallback HEAD 成功/错误与默认同 status/headers/content-length 空 body、
  非 GET 405、health/search 404、旧 3 个 retained 构造器 blame 404、新构造器
  保留 file/history/refs 并挂 blame；正常/错误/HEAD 后 A release、C load
  与读取，history active=0、CURRENT tombstone/索引/Git 指纹不变。
- typed errors/partial/只读：真实 dirty snapshot、legacy manifest 无
  source_revision、非 Git directory snapshot → 409
  `snapshot_revision_unavailable`；显式非 Git root → 409
  `history_repository_unavailable`；partialClone、`blame.ignoreRevsFile` →
  409 `history_repository_unsupported` 且工作树/Git 指纹不变；缺 tree
  object → 409 `history_object_missing`；shallow repo 与 256 KiB output-cap
  真实 200 partial（`complete=false`/`truncated`/`incomplete_reasons`/无
  cursor）与默认同代 parity。
- admission/ownership：单 worker holder 占用时 pinned A 真实 TCP 请求在
  admission 前固定 A 并排队，默认切 B 后仍返回 A 的 `recorded_commit`/
  lines；队列饱和 503 busy retryable；外部 A checkout 占唯一连接时 pinned A
  503 busy 不抢占而 B 可读、释放后恢复；确定性 body gate 第一帧前挂起时
  admission worker 空闲、B 可读、A 不能 release、C 容量满、HEAD 200
  默认 fallback 空 body 且返回后释放自身 guard、direct Router 未 poll
  Response 也保持 A ownership，gate drain 后 A 释放/C load 并读取；真实
  TCP zero-linger RST 后 A 释放、C load；全程 history active/pending=0、
  CURRENT/index/Git 指纹不变。
- 未在 retained HTTP fixture 中伪造的控制：Git < 2.45 的
  `history_git_unsupported` 由既有 `git_history_version` library 测试覆盖，
  retained 错误映射静态补齐；blame 5s Git subprocess timeout partial 由既有
  `git_blame_timeout` library 测试覆盖，HTTP 固定预算下不以 sleep 伪造。
  默认“无 configured root 且 manifest 无 root”分支因 retained service
  构造要求非空固定 root 不可达，已如上记录；不宣称生产热切换或全路由。
