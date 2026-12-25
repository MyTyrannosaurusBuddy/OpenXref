# HTTP/1 全文搜索断连信号隔离诊断矩阵（#181）

本票只做真实传输层观察能力诊断：不改默认生产 HTTP/1 transport、不把取消接入生产
`GET /api/v1/search`、不改 server/route/health schema/#179/#173/#56 契约、不实现
HTTP/2 或显式 cancel protocol。诊断使用公开临时真实 Git A/B fixture、loopback
listener、真实 TCP socket 与 test-only 取消 ownership/checkpoint hook（仅
`#[cfg(test)]`），不含私有 Android17、外网或真实用户查询/路径。

## 锁定依赖与测试范围

- 基线提交：`233ae30`（#180 契约合并后）；本诊断提交 SHA 见 issue 评论。
- 锁定依赖（`Cargo.lock` 原版本，未升级）：`axum 0.8.9`
  (`31b698c5f9a010f6573133b09e0de5408834d0c82f8d7475a89fc1867a71cd90`)、
  `hyper 1.13.1`
  (`0b4103e2402359816f712c8d94e2258d6a1af36030e67bdec27448b22526eb0c`)、
  `hyper-util 0.1.21`
  (`ddc03d96684f9226b8a787cdb71488417b53ab5ea8fdb1dac946cb9431cc8bff`)、
  `tokio 1.54.1`
  (`b52fd3255258d26fac7264ab5a76b53c13367136dc011d3d6ad4f8ed070396a3`)。
- **test-only dependency 范围**：仅在 `crates/xref-server/Cargo.toml` 的
  `[dev-dependencies]` 增加已锁定版本的 `hyper`（`http1,server`）与
  `hyper-util`（`http1,server,service,tokio`）；`Cargo.lock` 仅把两个已有
  package 加入 `xref-server` 的依赖列表，未新增/升级 crate。生产依赖、release
  binary、HTTP/1 路由与 transport 均未改。
- 诊断测试位于 `crates/xref-server/src/lib.rs` `#[cfg(test)] mod tests`
  (`http1_disconnect_signal_transport_matrix_diagnostic`)；测试通过
  `cfg(test)` 路由 `/api/v1/test/search-cancel` 复用 #179 合作取消 ownership，
  仅用于观察 handler future drop/cancel flag/worker 结束类型，不代表生产路由
  armed。生产 `/api/v1/search` 仍传 `cancel=None`。

## 诊断 fixture 与确定性同步

- 公开临时真实 Git fixture：commit A 建 generation A，commit B（增加/修改文件）
  建 generation B=CURRENT，之后写 dirty worktree 与 untracked future-C。诊断固定
  generation B pin；独立 raw blob oracle 从 `git ls-tree` + `git show <commit>:<path>`
  计算有序 byte/UTF-16 hits（B pin 6 条命中）与文件行；不调用 production search
  作为 oracle。
- 每个 cell 的查询为 `order_needle` 加唯一尾随空格（query parser 语义完全相同；
  避免 gate key 冲突），请求经真实 TCP 完整发送并解析。gate 设在
  **checkpoint #4**：非空候选文件已真实扫描/读取、line table 已建且首个 match 已收集
  后的下一个 checkpoint。此时 health 可观察到该请求 executing/in_flight=1、
  available_permits=1（parallel 时 2/2/0）。
- 真实网络事件：完整 GET 正常读响应；full drop FIN；`shutdown(SHUT_WR)` 后读侧
  保持开放并由客户端**实际读取** HTTP status/body 或 EOF/timeout；RST 用
  test-only `TcpStream::set_zero_linger()` 后 drop；并行两请求分别正常 GET 与 FIN
  断连。没有外层 task abort、假 socket 或 sleep 固定延迟决定结果；同步以 gate
  channel + server-side ObservedIo（透明转发原字节/原错误并记录真实 socket
  read EOF/error/write bytes/write error；axum::serve 仍使用真实 hyper-util auto
  HTTP/1 builder，hyper 对照使用真实 http1::Builder）+ bounded condition wait 完成。
- 每个 transport × 每个场景重复 **3 次**；每个 cell 结束都发真实 TCP
  `GET /api/v1/file?path=src/000_a.c&snapshot_id=<B>` 与生产
  `GET /api/v1/search?q=order_needle&snapshot_id=<B>`，与 raw blob oracle 对比并
  检查 gauges 回收。

## 观测矩阵结果（实测：Windows-x86_64，本机 3/3 重复一致）

`platform=windows-x86_64`；所有 45 个 cell 的请求均已完整发送/解析并到达
checkpoint #4；所有 cell 的 file/search recovery 均 true；所有 cell 结束时
`active_jobs=0, executing_now=0, in_flight_now=0, waiting_now=0,
available_permits=2`；`search_cancelled_before_start_total` 增量均为 0。
正常 GET 与恢复搜索响应与 raw blob oracle 的 ordered byte/UTF-16 hits 完全一致，
`snapshot_id=B`、`complete=true`、`truncated=false`、`next_offset=null`；正常
响应 200（JSON body 1496 bytes，server write 1625 bytes）。

| transport | 场景 | server read terminal | handler drop before release | client 实际读取/交付 | worker 结束 | 该 cell metrics 增量（started/finished/succeeded/cancelled） |
|---|---|---|---|---|---|---|
| `axum_serve_default_http1` | 正常完整 GET | none | false | 完整 200 JSON，与 raw blob oracle 一致（delivered=true） | succeeded | 1/1/1/0 |
| `axum_serve_default_http1` | 客户端完整 FIN close | `eof` | **true** | 不适用（client socket 已 close，无 response 交付） | cancelled | 1/0/0/1 |
| `axum_serve_default_http1` | `SHUT_WR` 后保持读侧实际读 | `eof` | **true** | `eof_zero_bytes`：读到 EOF 0 bytes，**未交付任何 HTTP status/body** | cancelled | 1/0/0/1 |
| `axum_serve_default_http1` | RST（`set_zero_linger`） | `error:ConnectionReset` | **true** | 不适用（client socket 已 drop） | cancelled | 1/0/0/1 |
| `axum_serve_default_http1` | 并行 normal+peer FIN | disconnect=`eof`; normal=none | normal=false; disconnect=**true** | normal 完整 200 JSON oracle 一致；disconnect 无交付；signal_crossed=false | normal succeeded; disconnect cancelled | 2/1/1/1 |
| `hyper_http1_half_close_false` | 正常完整 GET | none | false | 完整 200 JSON oracle 一致 | succeeded | 1/1/1/0 |
| `hyper_http1_half_close_false` | 客户端完整 FIN close | `eof` | **true** | 无交付 | cancelled | 1/0/0/1 |
| `hyper_http1_half_close_false` | `SHUT_WR` 后实际读 | `eof` | **true** | `eof_zero_bytes`（未交付 HTTP 响应） | cancelled | 1/0/0/1 |
| `hyper_http1_half_close_false` | RST | `error:ConnectionReset` | **true** | 无交付 | cancelled | 1/0/0/1 |
| `hyper_http1_half_close_false` | 并行 normal+peer FIN | disconnect=`eof`; normal=none | normal=false; disconnect=**true** | normal 完整 200 JSON oracle 一致；disconnect 无交付；signal_crossed=false | normal succeeded; disconnect cancelled | 2/1/1/1 |
| `hyper_http1_half_close_true` | 正常完整 GET | none | false | 完整 200 JSON oracle 一致 | succeeded | 1/1/1/0 |
| `hyper_http1_half_close_true` | 客户端完整 FIN close | none | **false** | 无交付（client 已 close）；server 仍写入 1625 bytes（响应尝试成功/无 write error） | **succeeded** | 1/1/1/0 |
| `hyper_http1_half_close_true` | `SHUT_WR` 后保持读侧实际读 | none | **false** | **完整 200 JSON（1496 bytes）与 raw blob oracle 一致（delivered=true）** | succeeded | 1/1/1/0 |
| `hyper_http1_half_close_true` | RST | none | **false** | 无交付；server write 0 bytes，`write_error=vectored:ConnectionReset` | **succeeded** | 1/1/1/0 |
| `hyper_http1_half_close_true` | 并行 normal+peer FIN | disconnect=none; normal=none | normal=false; disconnect=false | normal 完整 200 JSON oracle 一致；disconnect write 1625 bytes；signal_crossed=false | both succeeded（finished=2/succeeded=2） | 2/2/2/0 |

补充的并行/回收观察：所有 transport 的 parallel cell 两者均到达 checkpoint #4，
`gate_gauges` 为 `executing_now=2, in_flight_now=2, available_permits=0`；断开只影响
对应请求（normal response 始终 oracle 一致，未出现 cancel flag 串扰）；随后每 cell
的真实 file/search 恢复均通过，guards/permits 全部回到 `0/0/2`。`gate_gauges` 在
单请求 cell 为 `executing_now=1, in_flight_now=1, available_permits=1`。

原始逐 cell 脱敏 JSON（只含 scenario/transport/状态/计数，不含 query/path）
由测试以 `HTTP1_DISCONNECT_CELL {...}` 输出到 stdout；可复现命令：

```powershell
cargo test -p xref-server --lib http1_disconnect_signal_transport_matrix_diagnostic -- --nocapture --test-threads=1
```

说明：以上是本机 **Windows-x86_64** 实测；Linux/macOS 由同一测试在 CI 上运行，
OS 差异（尤其 RST 的 read/write 观察侧）以各自运行结果为准，不把本表外推到未测
平台。

## 结论：typed blocker 仍成立

1. **FIN/SHUT_WR 在 server TCP 读侧不可区分**：默认 `axum::serve` 与
   `half_close(false)` 在 full FIN close 和合法 `SHUT_WR` 均观察到 `eof` 并 drop
   handler future（worker cancelled）。默认 transport 对 `SHUT_WR` 的合法客户端
   实际只返回 0-byte EOF，未交付 HTTP 响应；因此不能把 read EOF 或 handler drop
   直接当客户端放弃/取消。
2. **`half_close(true)` 能保留 SHUT_WR 响应 ≠ 证明 FIN 已取消**：它让
   `SHUT_WR` 客户端实际读到完整 200 JSON oracle；但同一 transport 对 full FIN close
   也不 drop handler、worker 正常 succeeded 并尝试写出 1625 bytes 响应。即
   half-close 响应语义修复与可信 cancel 信号是两个独立问题；FIN 不能作为可信
   cancel。
3. **RST 也不是跨 transport 可统一依赖的 cancel 信号**：本机默认/`half_close(false)`
   在 read 侧看到 `error:ConnectionReset` 并 drop handler（cancelled），但
   `half_close(true)` 在 read 侧未观察到 terminal（none），仅在后续 write 报
   `vectored:ConnectionReset`，worker 仍 succeeded。RST 的观察依赖 socket 读写侧、
   transport 与 OS，不能据此推断所有环境都可可靠观察，不能与 FIN/EOF 混为一谈。
4. 继续保留 #179 typed limitation：
   `transport_disconnect_observation_unavailable` — 当前默认 HTTP/1 transport
   无法在 TCP/HTTP 层提供“仅客户端主动停止等待响应”的无歧义信号；生产
   `GET /api/v1/search` 仍不 armed，两个取消计数在真实 TCP 生产路径保持 0。

## 下一票选择（本票不实现）

候选 A：**最小 opt-in h2c HTTP/2 `RST_STREAM/CANCEL`（保留 HTTP/1 默认）**。
RST_STREAM 是按 stream 的显式协议 reset，语义上区别于 TCP FIN/半关闭；将
`RST_STREAM`（或 stream cancel）映射到现有 `SearchCancelOnDrop`/`SearchCancelFlag`。
代价是需要显式 opt-in HTTP/2 listener/协议分支（不改变 HTTP/1 默认），并验证
h2 正常响应、并发 stream、reset 时 worker/lease/permit 回收与 metrics。适合
能使用 HTTP/2 的客户端。

候选 B：**显式客户端 cancel 请求协议（仅 loopback，带授权/容量/生命周期边界）**。
用 request id/session token + cancel 消息，由独立受控通道/端点触发已有的 per-request
flag；在 server 端校验 loopback、授权 token、活跃请求归属、容量/速率/生命周期，
不得成为生产 debug endpoint。语义不依赖 TCP FIN/RST/OS；代价是增加客户端协作协议。

真实可做的 narrow acceptance（下一票）：
- 保持 HTTP/1 默认路由/行为、#179/#173/#56 契约与 health schema 不变；显式 opt-in
  开关/loopback 检查，默认关闭。
- 选定方案下用真实 TCP/HTTP 客户端验证：正常请求响应与 raw Git oracle 一致；
  仅明确的协议取消事件（HTTP/2 `RST_STREAM/CANCEL` 或显式授权 cancel）置位
  `SearchCancelFlag`，在受控 checkpoint 合作退出，无 partial 成功响应；
  FIN/SHUT_WR/普通 EOF 不触发取消；并行 stream/request 不串信号；`search_cancelled_executions_total`
  （或既有独立计量）正确、#173 store-before-permit 与 gauges/permit 恢复；随后
  file/search 正控通过。
- 若下一票无法在目标平台/依赖下验证协议事件可靠映射，则仍可按 typed blocker
  收敛，不引入猜测式 cancel。

## 回归与验证

本票新增诊断测试本身即完整回归覆盖：3 transports × 5 场景 × 3 repeats = 45 cells，
每 cell file/search recovery；另运行既有 Rust 测试、fmt、clippy 与 Python schema
套件，结果记录在 issue 评论与交付说明。未修改生产路由/health schema/#179/#173/#56；
未实现新 transport。
