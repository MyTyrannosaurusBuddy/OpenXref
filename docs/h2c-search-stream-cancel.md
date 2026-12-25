# Loopback opt-in h2c HTTP/2 全文搜索逐流取消（#182）

本票只实现**显式 opt-in、loopback-only、h2c HTTP/2 prior-knowledge** 的
`GET /api/v1/search` 逐流 `RST_STREAM(CANCEL)` 合作取消。默认 `axum::serve`
HTTP/1 transport 保持原状（#179/#181），不把 TCP FIN/SHUT_WR/EOF/handler
future drop 当取消；不实现显式 cancel endpoint、TLS/ALPN、HTTP/2 upgrade、
远程访问、其他 route 取消或新 MCP 功能。

## 显式模式与 CLI

```powershell
# 默认模式：HTTP/1 axum::serve，行为与 #179/#181 完全一致（默认关闭）
xref serve -i .xref -r <repo> --bind 127.0.0.1 --port 7890

# 显式 opt-in：loopback-only HTTP/2 prior-knowledge (h2c) 模式
xref serve -i .xref -r <repo> --h2c-search-cancel --bind 127.0.0.1 --port 7890
```

- `--h2c-search-cancel` 默认 `false`；`serve()` 在打开 index pool/router 之前
  校验 `--bind` 必须为 loopback，非 loopback（如 `0.0.0.0`）直接失败并报错
  `loopback`，不绑定/不启动/不需要 index 存在。
- h2c 模式在同一端口只接受 HTTP/2 prior knowledge（`PRI * HTTP/2.0` 连接
  preface），不协商 HTTP/1；向 h2c 端口发送 HTTP/1 请求不会得到 HTTP/1 200。
  默认模式仍是 HTTP/1，向默认端口发送 HTTP/2 prior knowledge 不会得到 h2 成功
  响应；模式边界已用真实 CLI 进程测过。
- 所有既有 route 仍由同一 axum Router 处理并可通过 h2c 正常访问（例如
  `/api/v1/health`、`/api/v1/file`、`/api/v1/search`）；但只有
  `GET /api/v1/search` 携带逐流取消 ownership，其他 route 的 reset/close 不触发
  取消。

## 可靠 reset 观察与取消语义

实现位于 `crates/xref-server/src/h2c_search_cancel.rs`，使用锁定依赖 `h2
0.4.21` 的 `h2::server` 直接驱动连接，以便按 stream 读取
`SendResponse::poll_reset(cx)` 的 typed 结果：

- **只有** Poll::Ready(Ok(Reason::CANCEL)) 才置位该请求已有的
  `SearchCancelFlag` 并丢弃 handler future（复用 #179 合作取消 ownership 核心：
  排队等待 drop 只计 `queue_cancelled_total`；已准入/未开始走
  `search_cancelled_before_start_total`；已运行在下一个 checkpoint 走
  `search_cancelled_executions_total`；不 abort blocking worker，保持 #173
  store-before-permit lease 与 #56 503/504 规则）。
- 正常完成、另一条 stream 的 reset、非 CANCEL 的 reset reason（如
  `INTERNAL_ERROR`）、h2 connection error（TCP EOF/FIN/SHUT_WR/GOAWAY）均**不**
  置位取消 flag：
  - 正常完成优先于同时到达的 reset（poll 顺序先 handler future；完成后的晚到
    reset 不会改写已记录的 success/metrics）。
  - 其他 stream 的 reset 只影响该 stream，另一 stream 可完整成功且不串信号。
  - 非 CANCEL reset / 连接错误：不置取消 flag，不伪造 200 响应；handler 继续
    正常完成，worker/metrics 按既有成功/错误路径结算。
- response body 发送使用流控容量等待，不无界缓冲；请求 body 通过 h2 RecvStream
  转成 axum Body stream（非搜索 route 也可正常 body/response 桥接）。
- 默认 HTTP/1 `v1_search` 不携带 h2 extension，仍传 `cancel=None`；h2c 的
  extension 只在观察到真实 `RST_STREAM(CANCEL)` 后 arm。test-only 观察 hook 仅
  `#[cfg(test)]`；没有生产 debug endpoint。

## 依赖与 release 变化

- **新增 production dependency**：`h2 = "0.4.21"`（及其 `fnv 1.0.7`，均来自
  crates.io 锁定版本）。选择原因：hyper 1.13.1 的 http2 适配在内部只把任意
  `RST_STREAM`/连接错误表现为 handler future drop 或 generic error，不能向业务
  handler 暴露 per-stream `Reason`；直接使用 `h2::server` 的 `poll_reset`
  可区分 `CANCEL` vs 其他 reset reason vs connection error/GOAWAY。
- `futures-util = "0.3"` 从 `[dev-dependencies]` 移到 `[dependencies]`（版本未变，
  0.3.34）用于请求/响应 body 流桥接；`xref-cli` 仅将 `h2 0.4.21` 加到
  `[dev-dependencies]` 供真实 CLI h2 wire tests 使用。
- `axum 0.8.9`/`hyper 1.13.1`/`hyper-util 0.1.21`/`tokio 1.54.1` 版本与默认 HTTP/1
  transport 不变；release binary 增加 h2/futures-util 代码，但默认运行模式完全
  不 arm h2 取消/不启用 h2c listener。

## 实测证据

### Server 单测（同进程真实 TCP h2 client/loopback）

`crates/xref-server/src/lib.rs` 新增
`h2c_search_stream_cancel_selective_matrix_and_recovery`（单测内部串行执行全部
阶段，避免全局 test observation 互相干扰），`cargo test -p xref-server --lib
h2c_search_stream_cancel_selective_matrix_and_recovery -- --nocapture
--test-threads=1` 实测 **1 passed**（约 13s，Windows-x86_64）：

1. **同一真实 h2c 连接两条并行 stream + 公开真实 Git A/B raw blob oracle**：
   - 固定 generation B pin；raw blob `git ls-tree`+`git show` oracle 校验
     `src/000_a.c`、`src/010_unicode.c` 等 hits 的 ordered byte/UTF-16 坐标、
     `snapshot_id`/`complete`/`truncated`/`next_offset`。
   - stream 1 与 stream 2 都 gate 在真实 checkpoint #4（非空候选已扫描/读取、
     首个 match 已收集）；gate gauges `executing_now=2/in_flight_now=2/
     available_permits=0`。
   - 客户端对 stream 2 发送真实 `SendStream::send_reset(Reason::CANCEL)`；
     test-only observation 记录 `stream_reset_cancel` 对应 stream 2 的 h2 stream
     id（与 stream 1 id 不同），未记录 stream 1 reset。
   - stream 1 得到完整 HTTP 200 JSON，与 raw blob oracle 逐字段一致；stream 2
     客户端收到 reset error（不是 partial 200）。
   - worker 指标：started=2、finished=1、succeeded=1、errored=0、panicked=0、
     `search_cancelled_executions_total=1`、`search_cancelled_before_start_total=0`、
     `queue_cancelled_total=0`；之后 gauges 归零、permits=2、pool 可用连接=2。
   - 同一 live 连接后续真实 `/api/v1/file` 与 `/api/v1/search` 恢复并匹配 raw
     blob oracle；随后对已完成 stream 1 发送晚到 CANCEL reset，整个 admission
     计数快照保持不变（不追改 success）。
   - 第三条 gate 在 checkpoint #4 的 stream 收到 `Reason::INTERNAL_ERROR` reset；
     observation 记录 `stream_reset_other_not_cancelled`，客户端收到 reset error、
     无伪造 200；release 后 worker 正常 succeeded（finished/succeeded +1），
     cancellation 计数不变。
2. **真实排队取消**：1 worker；stream 1 在 checkpoint #4 阻塞时 stream 2 进入
   `waiting_now=1`；对 stream 2 发 CANCEL reset → `queue_cancelled_total=1`、
   waiting=0、started 仍 1（不启动第二个 blocking work）；释放 gate 后 stream 1
   完整 200 oracle，stream 2 reset error，lease/permit gauges 回收。
3. **已准入/未开始取消**：worker 在 prestart gate 时 health 为
   `queue_acquired_total=1/in_flight_now=1/available_permits=0/executing_now=0/
   executions_started_total=0`；真实 CANCEL reset → flag 置位并 drop handler
   future；释放后 `search_cancelled_before_start_total=1`，started/finished/
   succeeded/errored/`search_cancelled_executions_total` 均 0；后续 file/search
   恢复。
4. **错误/期限优先级保留**：h2c 正常 wrong pin 409 `snapshot_mismatch`、非法
   `sym:needle` 400 `bad_request`；wrong pin + prestart CANCEL reset 仍按
   errored 结算（before-start/running cancel=0）；`Duration::ZERO` deadline 正常
   返回 504 `search_deadline_exceeded`，deadline + prestart CANCEL reset 仍按
   deadline/errored 结算（不冒充取消）。
5. **连接级事件分离**：
   - 客户端完整 TCP FIN/EOF close：observation
     `connection_error_not_cancelled`；不置 cancel，release 后 worker succeeded；
   - 客户端 `SHUT_WR` 半关闭：observation
     `connection_error_not_cancelled`；不置 cancel，worker succeeded；
   - 通过 loopback TCP proxy 向真实 h2 连接注入 wire-level client GOAWAY
     frame：h2 server 未向该 stream 报 connection/goaway error；现有 stream 正常
     完成 HTTP 200 oracle、worker succeeded、cancel 计数 0（记录实际观察
     `goaway=None outcome=response_200_oracle`，不伪称 reset-specific 取消）；
   - 对同一 stream 注入重复两次真实 wire `RST_STREAM(CANCEL)`：首次被观察并取消
     一次，重复帧不重复计数（started=1、cancelled=1、finished=0、事件计数=1），
     lease/permit 回收，新连接 file/search 恢复。
   - 所有阶段均无外层 task abort、无 fake socket、无 timeout 冒充协议事件；连接级
     阶段使用真实 TCP shutdown/真实 HTTP/2 wire frame。

### CLI 真实进程测试

`crates/xref-cli/tests/h2c_search_cancel_serve.rs` 实测 **2 passed**（约 16s）：

- `xref serve --help` 包含 `--h2c-search-cancel`、`HTTP/2 prior-knowledge`、
  `loopback`、`RST_STREAM(CANCEL)` 文案。
- `--h2c-search-cancel --bind 0.0.0.0` 对有效 index 与缺失 index 都在启动前失败，
  stderr 含 `loopback`（不启动/不创建服务）。
- 默认无 flag 的真实 CLI server：HTTP/1 真实 health/search 正常（query 命中
  2 条，dirty/future 不泄漏），HTTP/2 prior-knowledge client 无法得到成功 h2 响应。
- 显式 `--h2c-search-cancel` 的真实 CLI server：HTTP/2 prior-knowledge 真实
  health/search/file 正常（search 2 条 hits、byte/UTF-16 坐标与 commit B raw
  fixture 一致；file 两行内容正确；dirty/future 不可见）；向 h2c 端口发送 raw
  HTTP/1 请求不会被回答为 HTTP/1 200。
- 默认 HTTP/1 模式对 h2c prior-knowledge 请求拒绝；h2c 模式对 HTTP/1 请求拒绝。

## 回归

- 默认 HTTP/1 / #179 测试路由、#181 45 格隔离诊断、#173 lease 顺序、#56
  503/504、health schema / 现有 API 与 Python schema 套件均保留，结果见 issue
  评论的实跑命令；无私有 Android17/Soong 或性能规模外推。
- 仅使用公开临时 Git A/B fixture、loopback；未写树外输出文件/未删除文件。
