# Opt-in retained 服务固定代 HTTP file/xref 薄路由（#191 / #34）

`crates/xref-server/src/retained_http.rs` 提供 **service-internal opt-in
Router harness**，把既有 `GET /api/v1/file` 与 `GET /api/v1/xref` 读语义接入
#188 `RetainedService` / #185 retained pool registry。它仅由库调用方显式
构造：

```rust
let service = RetainedService::new(index_dir, repo_root, options)?;
service.initialize_default(&gen_a)?;
let app = retained_file_xref_router(Arc::clone(&service));
// 调用方自行绑定/挂载真实 TCP listener；harness 不暴露管理端点。
```

**明确未接生产**：默认 `xref serve`、`AppState`、默认 Router、CLI flags、
MCP、Web、OpenAPI/公开 API schema、部署、watcher/GC/删除、远程 token、跨项目
或请求传入 root/workspace 选择均未改变；除 `file`/`xref` 外的路径在 opt-in
harness 返回 404，不假装支持；不做 history HTTP session/page token 迁移。
操作员只能通过进程内既有 `RetainedService::{initialize_default,
switch_default, pin_generation, release_resident}` 显式管理默认代/驻留代，
不新增管理 HTTP API。

## 读路径与语义复用

- 复用既有 `ApiQuery<V1File>` / `ApiQuery<V1Xref>` 参数提取、字段类型校验、
  unknown-extra 行为与 typed `ApiError` 400 envelope；请求参数/成功响应/
  query 错误与默认单快照服务器逐字节一致（JSON 序列化在
  `execute_prepared` 内完成，ownership 仍被持有）。
- 复用既有 `file_window_json`（GET 无 context work budget）与
  `point_xref_json`（0-based line/UTF-16 character，UTF-16/byte 坐标来自同一
  构造器），不新造第二套读/裁剪/预算语义。
- 无 `snapshot_id` 参数：在 admission 之前从内存默认代原子取得 `PreparedRequest`
  （不读 `CURRENT`）。显式 `snapshot_id`：按字节原样作为 `Pinned` 选择器，
  只选择**已驻留**代；不 trim、不 cold-load、不回落默认；空/空白/非法/
  `CURRENT`/穿越路径/未知/非驻留 pin 均为 typed failure。
- 选择发生在 admission 之前；`PreparedRequest` 固定代 ownership 覆盖排队、
  checkout/执行、JSON 序列化与 HTTP response body 生命周期。已入队请求即使
  默认代随后 CAS 切换，仍执行其已捕获的固定代。
- `RetainedResponse` ownership guard 存在 HTTP response body stream 内（分块
  16 KiB 输出以让 TCP/HTTP 背压保持 body/guard 存活）；正常完成、HEAD body
  剥离、客户端断开、响应取消/丢弃均 drop body 并释放真实 pool reader lease/
  跨代容量；外部直接持有的 `RetainedResponse` 同样到 drop 才释放。响应结束后
  非默认代才可 `release_resident`，释放后 C 才可显式 `pin_generation` 装载。
- 继续沿用 #185 `max_resident_generations`/`workers_per_generation`/
  `max_total_sqlite_connections`、#188 bounded admission queue/timeout、
  per-generation `SearcherPool` checkout（无跨代连接抢占/新建 pool）与 #57
  required reader lease。读路径不写 `CURRENT`、manifest、content packs、
  segments 或主 SQLite 文件（仅既有 `.reader-leases`/正常 SQLite sidecar）。

## Opt-in HTTP typed error 映射

错误正文保持现有 API v1 closed envelope：`{error, code, retryable}`（仅
`busy` 为 retryable=true 并带 `retry-after: 1`）。所有 code 均属于既有
`error.schema.json` enum，未新增公开成功 schema 字段/路径。

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| 参数解析/query 校验失败 | 400 | `bad_request` | 与默认路由 `ApiQuery` 相同 |
| file 不存在 / xref 文件或位置不存在 | 404 | `not_found` | 既有构造器错误原样保留 |
| 响应过大 / 文件不可用等 query 错误 | 413 / 409 / 500 | 既有 `response_too_large` / `file_content_unavailable` / `internal` 等 | `RetainedServiceError::Query` 映射回既有 ApiError code |
| 显式 pin 非驻留（含未加载 C） | 409 | `snapshot_mismatch` | 不 cold-load、不回落默认、无 admission/load 变化 |
| 显式 pin 空/空白/`CURRENT`/非法/穿越格式 | 409 | `snapshot_mismatch` | 与默认单快照路由对非法/空 pin 的 conflict 行为一致；message 含原因 |
| 未初始化内存默认代（无 pin 请求） | 503 | `busy` | retryable=true，operator 需显式 `initialize_default` |
| admission 队列满 | 503 | `busy` | retryable=true，message 含 `saturated`；service typed `QueueSaturated` |
| admission 等待超时 | 503 | `busy` | retryable=true，沿用 queue timeout 语义/计数 |
| 无空闲 SQLite connection（单代/多代容量或外部 checkout 占用） | 503 | `busy` | retryable=true；**opt-in 兼容差异**：默认单快照 route 对 no idle connection 为 500 `internal`，opt-in 明确映射为可重试容量失败，不抢占/不回落 |
| queue closed / worker failed / panic / serialization / generation mismatch / 其他内部服务错误 | 500 | `internal` | retryable=false |

不存在的 route 返回 Axum 404（不伪装 JSON 成功/已支持）；存在 route 的非 GET
方法（如 POST `/api/v1/file`）返回 405；GET-only 路由沿用 Axum 默认 HEAD
语义：同 status/headers、空 body（成功或 typed error 均如此）。

## 真实测试与范围

`crates/xref-server/tests/retained_http_file_xref.rs`（3 项，真实 A/B/C Git+
index、raw Git blob/UTF-16 坐标 oracle、real TCP、尾部 dirty/untracked、B 引用
A content pack）：

- 无 pin 默认 A、显式 pin A/B 各自文件行与 `shared_name` 符号 UTF-8/UTF-16
  定义坐标；与默认单快照 A 路由的成功/错误/HEAD 响应逐字节/逐字段对拍；
  非法/空/非驻留 pin 与 C 不驻留 typed 409 无 fallback、无 load/admission/
  default 副作用；默认 A→B 新无 pin 选 B、显式 A/B 固定、wrong expected CAS
  保留 B、回滚 B→A；capacity pin C typed 失败且默认不变；non-file/xref 404、
  POST 405；CURRENT/索引主文件字节指纹不变。
- 单 worker 占用时，已 prepare 默认 A 的真实 TCP 请求在 admission 排队后把
  默认 CAS 切到 B，仍返回 A 原始 Git 内容；新无 pin B；显式 A/B 固定；队列
  满 typed 503 busy（`saturated`，无执行/不 fallback）；queue timeout typed
  503 busy（timeout 计数）；单代外部 checkout 占满无空闲 connection typed
  503 busy 不抢占、释放后恢复；多代中占住 B checkout 时 A 请求不受影响、B
  typed busy，释放后恢复；并发 A/B 真实请求各按固定代成功；未初始化 default
  与未驻留 pin typed 失败且零 load attempt。
- 外部 `RetainedResponse` holder 保持 B pool/lease，`release_resident(B)`
  fail-closed `PoolStillReferenced`，drop 后释放并允许 C `pin_generation` 与
  HTTP 读取 C；确定性 HTTP Response 层：`retained_file_xref_router` 的
  `oneshot` 返回未 poll/drop body 的 Response 时仍保持 B lease、release
  fail-closed，drop Response 后才释放；真实 TCP 完整读取 B 大响应后 release
  才成功，随后 C 可装载并读取；`CURRENT` 不变、索引主文件指纹一致。
- 现有 Rust `api_v1`/`retained_service_ownership`、CLI/API schema regression
  保持通过；公开 OpenAPI path set/schema 不变（opt-in harness 不加入默认公开
  路由）。CI 覆盖 Linux/Windows/macOS 与 package/schema gate；CI 取消不称
  green。
