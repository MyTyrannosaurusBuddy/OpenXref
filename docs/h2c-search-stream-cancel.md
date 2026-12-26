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

## 传输资源边界（#182 P1 窄修）

为避免新 opt-in H2 transport 成为绕过 #36 worker admission 的无界响应/任务池，
`h2c_search_cancel.rs` 使用固定保守常量（仅作用于新 opt-in loopback h2c，
默认 HTTP/1 不受影响）：

- **连接/握手**：最多 `32` 个活跃连接（含未完成 handshake 的任务，
  `Semaphore` 准入）；每个连接未完成 HTTP/2 preface handshake 有 `2s` 超时
  （**仅指握手完成，不是通用 idle connection timeout**，已建立连接的 idle 不
  受该 2s 限制）；超过连接上限的新 accepted TCP 在 handshake/进入 app 之前直接
  关闭，不占用 worker router；listener 临时 `accept` 错误以
  `10ms..500ms` 有界 backoff 重试，不会无故终止 serve。
- **每连接 SETTINGS 与本地缓冲**：初始 HTTP/2 SETTINGS 中显式发出
  `SETTINGS_MAX_CONCURRENT_STREAMS = 16`（wire 设置，不再是无上限默认值）；
  每流 `max_send_buffer_size = 64 KiB` 是 `h2::server::Builder` 的**本地
  send buffer 配置，不是 HTTP/2 SETTINGS 字段**。
- **每流/全局任务 admission 与回收**：全局 `32` 个 stream 任务/响应 slot；在
  `connection.accept()` 返回后、spawn handler 之前以 `try_acquire` 获取，超限
  立即 `RST_STREAM(REFUSED_STREAM)`，不进入 axum router、不启动 handler。slot
  直到 handler 完成且 response body 发送/关闭 cleanup 结束才释放；非 CANCEL
  reset / connection error 分支中 `handler.await` 自然完成的 work 也继续占用
  slot，不能提前释放；连接 slot 同时保持到该连接所有 live stream task 完成。
  accept loop 在连接仍活跃时持续 `try_join_next` 并在 `select!` 中等待
  `join_next`，及时回收已完成 task handle/result（空闲活跃连接也会 reap）；
  连接结束后仍 drain 全部 live task，不 abort blocking worker。因此长期连接
  的 JoinSet retained len 峰值由当前活跃任务/及时回收决定，不随历史请求数增长，
  idle 后回到 0。
- **写侧 idle deadline**：response body 等待 flow-control capacity 时每次等待
  最多 `2s` 无进展；`2s` 是**流控窗口等待的无进展 idle 上限，不是绝对送达
  时限或 TCP flush 保证**。超时发送 `RST_STREAM(INTERNAL_ERROR)`（不是
  `CANCEL`）、丢弃待发送响应并释放 stream slot。search 的 `SearchCancelFlag`
  不因此置位（`search_cancelled_*` / `queue_cancelled_total` 不变，不误归因），
  不 abort 已运行的 blocking worker（#173 lease/store/permit 仍由既有 recovery
  路径结算）。
- 所有计时/槽位观察仅通过 `#[cfg(test)]` test observation 暴露，无生产 debug
  endpoint；上述常量是固定保守值，文档化为本 opt-in 模式的边界。

实测（同进程真实 TCP h2/loopback，Windows-x86_64）：

- raw client 读取服务器初始 SETTINGS，验证显式 `MAX_CONCURRENT_STREAMS=16`。
- 真实未完成 handshake（只发送部分 preface）在 `2s` 上限后被关闭并释放连接
  slot；第 33 个真实 TCP 连接在 handshake 前被拒绝/关闭，32 个连接 slot
  全部回收。
- 两个真实 `SETTINGS_INITIAL_WINDOW_SIZE=0` 客户端各发 16 个真实
  `GET /api/v1/file`（共 32 个 200 HEADERS，响应 body 留在发送层），全局
  stream slot 达 32；第三个连接发真实请求被 `REFUSED_STREAM` 拒绝、未进入
  handler（`stream_slot_acquired` 仍为 32）；在 `2s` idle deadline 内 32 个
  响应全部 `response_write_idle_timeout` 并发送 `INTERNAL_ERROR` reset、slot
  归零；worker 已完成 32 个 file 请求（`executions_finished_total=32`、
  `search_cancelled_executions_total=0`、`search_cancelled_before_start_total=0`、
  `queue_cancelled_total=0`、`active_jobs=0`，无 worker abort）。随后真实
  file/search 请求恢复并匹配 raw blob oracle，无错误取消计数。
- 同一连接选择性 reset 及两个真实连接相同 numeric stream id（均为 1）的
  正常/reset 回归保留：仅一条连接被 CANCEL 的 search 取消，另一条同 id
  search 完整返回 200 raw oracle。
- **长期活跃连接 task 回收回归**：同一 live h2 连接连续发 160 个真实顺序
  `GET /api/v1/file`（全部 200 + raw lines oracle），test-only 观测 retained
  join handle len 峰值保持有界（`<= 4`；逐请求 len 不随历史增长）、
  `stream_task_reaped` 事件 >=160；连接保持打开并 idle 时 retained len 回到
  0、active stream slots=0、active connection slots=1；随后同一连接真实
  `/api/v1/search` 仍返回 200 raw oracle，worker 总计 161/161 成功、取消计数
  全 0、`active_jobs=0`。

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
