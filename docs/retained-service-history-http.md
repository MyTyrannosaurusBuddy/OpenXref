# Opt-in retained 固定代单文件历史分页 HTTP 适配（#194 / #34）

`crates/xref-server/src/retained_http.rs` 新增 **显式构造的 service-internal
opt-in Router harness** `retained_file_xref_history_router(Arc<RetainedService>)`，
在既有 `GET /api/v1/file`、`GET /api/v1/xref` 之外挂载既有
`GET /api/v1/file/history/pages`（#84 / #180 请求/响应/错误字段契约），复用
#188 `RetainedService::{open_history_session, continue_history_session}` 与
#83 单文件 `FileHistorySession`。既有的 `retained_file_xref_router` 保持只挂
`file`/`xref` 不变（历史路径仍 404），避免改变已验收 #191 harness 的路径集合。

**明确未接生产**：默认 `xref serve`、`AppState`、默认 Router、CLI flags、
MCP、Web、公开 OpenAPI/API schema、部署、watcher/GC/删除、管理 HTTP、远程
token、跨项目/root 选择、单目录历史分页或热切换均未改变。调用方需显式构造
`RetainedService`、通过 operator-only 方法初始化/驻留显式 generation 并自行
绑定 loopback TCP listener。只有 `file`/`xref`/`file/history/pages` 被挂载；
其他路径 404；非 GET 方法 405；HEAD 与默认 #84 路由一致显式 405 +
`Allow: GET` 且零副作用（不消耗 token、不创建 session、不进 admission/Git）。

## 请求与 token 语义

- 初始请求严格复用 #84 query 白名单/一次性 percent+UTF-8 校验：
  `snapshot_id`（必填非空/非空白，字节原样作为显式 `Pinned` 选择器，只选择
  已驻留 generation，不读 CURRENT、不 cold-load、不回落默认）、`path`（必填
  非空 literal repo-relative 路径）、可选 `page_size`（严格整数
  `1..=page_size_max`，默认 store `page_size_default`，不 clamp）。未知/重复/
  非法 encoding/未知字段与 `page_token` 混用均为 typed 400。
- 继续请求只接受唯一 `page_token`；不接受 `snapshot_id`/`path`/`page_size`。
- Opaque token 保持 #180 `fhp1:<32hex sid>:<seq>:<64hex mac>` 形态：
  - sid 编码**服务实例随机 64-bit nonce + 内部 session serial**；
  - MAC 为每 `RetainedService` 实例随机 32-byte key 的 keyed BLAKE3，域分隔
    `xref-file-history-page-token-v1`，覆盖 sid、seq、session snapshot_id、
    session path；
  - 因此 token 绑定服务实例、选定 generation/snapshot、原 session/path/位置；
    跨 `RetainedService` 实例/进程重启/其他路由（包括默认 #84 store）的新旧
    token 均 typed 拒绝，不依赖进程内可能复位的单调 owner id。
- 继续校验（syntax → 实例 nonce/sid → session 存在 → MAC 绑定 → seq）全部在
  `acquire_admission` 之前完成；取得 #188 lock-free `delivery_pending`
  独占 reservation 后、admission/Git 前**再次**校验 `http_next_seq`，因此即使旧
  请求在预校验后延迟到赢家完成，也会只返回 409 conflict、不消费页面、不进
  admission、不取消/影响赢家 session。未知/跨实例/过期/终态 token → 410
  `file_history_page_unavailable`；篡改/绑定/未来 seq → 409
  `file_history_page_mismatch`；已消费/旧 seq replay → 409
  `file_history_page_conflict`；`dhp1` 跨类型 token → 409 mismatch；语法错/空
  token → 400 `invalid_page_token`。错误/日志/诊断不包含 raw token 或内部
  root/session 标识。
- 既有 #188 session 的 lock-free `delivery_pending` CAS 与内部 id 隔离继续
  阻止并发双推进；HTTP `http_next_seq` 的 CAS 前进、terminal/错误清理以及
  待交付 session 生命周期都在同一 delivery 所有权内完成，并且**只在完整
  HTTP 响应 body 正常交付后**才提交/保留；旧 token replay 不会再次消费页面。
  并发同 token 恰一个 200、另一个 typed 409 conflict（无双重推进/无跳页）；
  延迟旧请求在 terminal 场景只得到 typed 410 unavailable（session 已清理），
  不增加 admission/页面消费。
- 响应继续使用既有 18 字段 `file_history_page_json`（`snapshot_id` 为固定
  所选代；`entries`/预算/partial/shallow/incomplete reasons 原样；仅
  `next_page_token` 为正常 continuation token 字段，终态 null）。opt-in
  history 成功响应采用 HTTP/1.1 chunked framing（不设 Content-Length），以便
  body completion 边界明确为流被 poll 至结束（`None`）而非 handler 返回
  Response；默认 #84 路由仍保持既有 Content-Length framing，JSON 字段/语义
  不变（兼容差异仅传输 framing）。**客户端影响**：opt-in history 成功响应没有
  `Content-Length`，客户端不能据其预判 body 长度或认为 header 到达即完成，
  必须按 HTTP/1.1 chunked（终止 chunk/EOF，即服务端 body stream poll 到
  `None`）读取并判断完整交付；标准 HTTP 客户端透明解码 chunked，JSON/paging
  字段不变，但自定义 raw-socket 客户端必须支持 chunked 解码（或改用默认 #84
  路由的 Content-Length 行为）。

## 所有权、限额与生命周期

- 初始页在 admission 前固定所选已驻留 generation 的 `PreparedRequest`/pool
  ownership；`RetainedResponse` ownership guard 存入 HTTP response body stream
  （16 KiB 分块），正常 drain、HEAD body 剥离、客户端 RST/断开、取消都只在
  body drop 时释放 response 侧 ownership。
- 非终态首/续页额外把**待交付 session/HTTP sequence ownership** 绑定到 body
  生命周期：初始页 reservation 占用 session delivery slot，续页 guard 持有
  #188 delivery reservation 与 expected/next seq；只有 body stream 被完整
  poll 至结束才 commit（初始页释放 delivery slot 保留 session；续页 CAS
  推进 seq 后释放 delivery slot 保留 session）。若原 body 尚未首次 poll 或
  未完整交付即被 drop（客户端 zero-linger RST、direct Router 未 poll 即 drop、
  body error/cancel），guard fail-closed 只终止/移除自己拥有的 session，释放
  pending initial 容量与 reader lease；不会误删随后合法新 session 或已交付
  token。terminal response 无 pending guard，仅 response ownership 持有 pool
  到 body drop。
- 活跃 session 持有自己的 `Arc<SearcherPool>` 与 #57 reader lease（跨页不持有
  SQLite checkout）；未终态/未过期时不能 `release_resident` 该旧代或占用容量
  装载 C；terminal/cancel/expiry/error cleanup 移除 session 后，最后一个
  response holder drop 才允许 `release_resident`/装载 C。
- 复用 `FileHistoryPagesOptions::effective()` 的容量/TTL/页大小/scan/output
  clamp：默认 page size 20/max 100、active sessions 32、idle 300000ms、
  lifetime 1800000ms、scan 256、output 262144；测试可注入 clock/更小 limit
  （如活跃 session=1、idle=100ms、lifetime=1000ms、page_size_default=1/max=4、
  scan/output 自定义），HTTP 响应与 `history_stats()` 报告实际生效值。
- 全部请求走 #188 bounded admission queue/worker 与 per-generation pool
  checkout/connection cap（保存 #191 的 `NoIdleConnection`→503 busy 兼容差异）；
  queue timeout/cancel 不泄漏 pending initial reservation/session，取消排队
  continuation 不消费 token/页面，恢复后原 token 仍可用。
- 只读：不写 CURRENT/manifest/content pack/DB 主文件；历史锚定 manifest
  recorded commit，不跟随 live HEAD/new commit/dirty worktree/untracked。

## Opt-in HTTP typed error 映射与兼容差异

错误 envelope 沿用闭集 `{error, code, retryable}`（仅 `busy` retryable=true
并带 `retry-after: 1`；所有 code 均属于既有 `error.schema.json` enum）。

| 条件 | HTTP status | code | 说明 |
|---|---|---|---|
| query 白名单/重复/encoding/page_size/token 语法 | 400 | `bad_request` / `invalid_page_token` | 与 #84 共享解析/消息 |
| 缺失/空 snapshot_id 或 path | 400 | `bad_request` | 与 #84 消息一致 |
| 历史库/路径/Git 错误 | 既有 400/404/409/500 | 既有 `history_api_error` code | `history_object_missing`/`snapshot_revision_unavailable`/`history_repository_*`/`not_found` 等 |
| 显式 pin 非驻留/非法/空白包裹 | 409 | `snapshot_mismatch` | 不 cold-load/不回落默认；message 为 retained service 格式（与默认单快照的 loaded snapshot message 兼容差异） |
| token 篡改/绑定/未来 seq/dhp1 | 409 | `file_history_page_mismatch` | 不改 session/不消费页 |
| token replay/并发 | 409 | `file_history_page_conflict` | 无双重推进 |
| token 未知/跨实例/跨路由/重启/过期/终态 | 410 | `file_history_page_unavailable` | 统一 unavailable message（默认 #84 对 expired 的 message 更具体，为兼容差异；status/code 一致） |
| active session 容量满 | 429 | `file_history_pages_capacity_reached` | 默认 #84 映射一致，retryable=false |
| admission queue 满/超时、无空闲 SQLite connection | 503 | `busy` | retryable=true + `retry-after: 1`；no-idle 的 503 vs 默认 500 继承 #191 opt-in 兼容差异 |
| worker panic/序列化/内部锁等 | 500 | `internal` | sanitized；不泄漏 token/root |

## 真实测试与范围

`crates/xref-server/tests/retained_http_file_history_pages.rs`（6 项，真实
A/B/C Git 固定代、raw `git log` oracle、real TCP、注入 clock、确定性
admission/body barrier）：

- 固定代 A/B/C 同路径真实不同历史（A=5/B=6/C=7 commits）：A 页首后切默认
  B，无 pin file/xref/显式 B history 见 B；A token 在默认切换、回滚、显式
  pin、新 future commit D/dirty worktree 后继续返回 raw A 序列直至 terminal；
  C 未驻留不可查询；active session 阻止 release A/C 容量；terminal cleanup
  后 release A 并显式装载 C 读取其 raw 历史；CURRENT/主文件指纹不变。
- query/error/token/HEAD：缺失/空白 snapshot、缺 path、page_size 边界/非法、
  未知/重复/坏 encoding、混用 page_token、坏语法/dhp1、错误/非驻留/空白包裹
  pin、篡改 MAC/seq/sid、GET-only 同 ^ old router 404、旧默认路由未挂载、
  HEAD 405+Allow GET 零副作用、POST/PUT/DELETE/PATCH 405、跨路由 token 410、
  零 admission 计数、错误响应无 root/raw token 泄漏。
- replay/conflict/expiry/capacity/limits/restart：默认页大小与自定义
  scan/output 生效值、单 session 容量 429、旧 token replay 409 conflict、
  完整分页 raw oracle、idle/lifetime 注入 clock 过期 410 + 清理/recovery、
  新 `RetainedService` 实例旧 token 410 零 admission、跨实例 token 双向拒绝、
  新 token 恢复、并发同 token 恰 1×200+1×409 conflict 且后续序列无重复/跳页；
  terminal/expiry 后非默认 A 可释放。
- admission/cancel/body gate：单 worker holder 确定性阻塞 + real TCP queue
  timeout 503 busy + deterministic request-future poll/drop 取消 queued
  initial/continuation（pending/session 不泄漏、取消 continuation 不消费
  token、恢复后原 token 返回预期页）+ real TCP 排队初始页固定代；connection
  cap 占用 checkout 503 busy 恢复；BodyGate 第一帧 barrier 下：延续响应 held
  时并发/重放同 token 立即 typed 409 conflict 且 held 响应恢复后序列无重复跳页，
  terminal 初始页 response body held 阻止 C 装载、drain 后释放；real TCP
  zero-linger RST 在 gated terminal body 释放 last ownership 后装载 C；
  CURRENT/主文件指纹不变。
- 并发/延迟旧请求确定性回归：注入 GateClock 在第二个请求第二次 session
  lookup 处 barrier，赢家完成非终态页并 commit 后旧请求 409 conflict、不增
  admission、不消费 terminal 页；赢家新 token 继续完整 raw A 拼接；terminal
  token 同样延迟旧请求在赢家清理后 410 unavailable、旧请求零 admission。
- P1-2 未 poll body 生命周期回归：已注入 clock=0、max_active_sessions=1、默认
  B、nonterminal A，pre-poll gate 在原始 body **首次 poll 前**挂起并由
  DropSignal 显式 drop 原 body；真实 TCP zero-linger RST 分别覆盖非终态首/续页，
  验证 body drop 后 active=0、A 可释放/lease=0、B fresh history 无 429；
  另覆盖正常 pre-poll gate resume + chunked 完整 drain 提交（首/续 token 可用）、
  direct Router `Response` 未 poll 直接 drop 清理、随后新 session/token 正常。
- 既有 #191 file/xref router/测试、#188 service 测试、默认 `api_v1` 及公开
  OpenAPI/schema 回归保持；本票不宣称完整 HTTP 热切换或生产部署。
