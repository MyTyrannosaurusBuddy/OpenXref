# OpenXref API v1 契约

本文是当前公开 API 的权威说明。`docs/ui-symbol-links-plan.md` 是历史设计计划，
两者冲突时以本文和实际 handler 为准。

## 1. 基本约定

- 快照不可变：`snapshot_id` 即索引 generation（例如
  `gen-1796982958961`）。请求可带 `snapshot_id`；不匹配返回 `409`。
- 当前前端在 stats 成功后固定 snapshot identity；此后所有快照读请求自动携带
  `snapshot_id` 并校验响应。`409` 或响应 snapshot 不匹配时显示显式 Reload，
  不把旧 symbol_id/坐标交给新代。`stats` 是唯一的 bootstrap 未 pin 请求。
- 行/字符：**0-based UTF-16 line/character**，范围是半开区间
  `[start, end)`。API 的 `line`、`character` 与 URL 的 1-based `line/char`
  不同，前端负责转换。
- 当前索引格式：`INDEX_FORMAT=22`。旧格式（包括 21）在加载器、GC 和
  `import-scip` 入口明确拒绝并提示重建；不做原地迁移，`xref index` 会发布全新的
  22 代并保留旧代目录。文件 path identity 保留原始大小写，固定 snapshot 的文件
  API 只接受 exact path；substring path search 是匹配策略，不是身份解析。
  显式 case-insensitive resolve/quick-open 留给后续入口。
- 关系证据（`symbol_relationships`）在格式 22 的 DDL 内建约束：
  `UNIQUE(origin, source_raw_symbol, target_raw_symbol, is_reference,
  is_implementation, is_type_definition, is_definition)`，且
  `source_file_id NOT NULL REFERENCES files(id) ON DELETE CASCADE`。
  同一 origin 下两文档报告相同 raw 端点与四个 flags 只保存一行，provenance 采用
  **最小 source_file_id**（端点 id 取该 source document 的行）；因此跨文档同 raw
  spelling 的 `local N` 边也会折叠为一行并归属最小文件，属于已声明边界。
  关系端点与 descriptor 共用跨 origin 元数据冲突检查：冲突时 fail closed，
  placeholder 被真实 descriptor 物化时符号行 `origin` 更新为真实 descriptor 的
  origin；`merge_symbols_batch` 在删除被合并符号前重映射关系 source/target 端点，
  不靠 CASCADE 静默丢边；`symbol_file_roles` 只返回 `scheme='l1'`，SCIP
  ForwardDefinition 不进入 L1 合并。关系端点 canonicalization 失败报告受影响边数
  与最多 8 条 `origin/relationship_id/reason` 样本；`import-scip` 修复的边数显式
  写入 manifest 的 `import.relationship_endpoints_repaired` 与 CLI 报告。
- `origin` 是 SCIP 导入上下文。缺省时按 coverage 合并所有有效 origin；
  未覆盖文件回退 L1。`origins` 字段列出该目标的有效证据来源。
- `confidence` 是当前语义，不是原始导入值。导入时的 `exact` 统一输出为
  `heuristic`，并附 `confidence_scope: "import"`；普通证据为
  `confidence_scope: "current"`。`exact` 只表示导入审计，不等于当前构建输入
  已验证。
- 错误响应为 `{"error": "...", "code": "...", "retryable": bool}`。所有
  API 响应（成功与失败）的 `Content-Type` 都是 `application/json`。缺少
  必填参数、负数/溢出数值、重复的已知参数（例如两个 `limit`）以及已知
  参数类型错误（例如 `limit=abc`）都由 typed extractor 归一为
  `400 code=bad_request` 的统一 JSON envelope，不再返回框架 plain text。
  未知文件/路径或未知 symbol 返回 `404 code=not_found`，不是空 `200`。
  `503` 表示 admission 队列超过 `OPENXREF_QUEUE_TIMEOUT_MS`（默认
  10000ms），带 `Retry-After: 1`；客户端应退避重试，而不是把 503 当成空结果。
  `504 code=search_deadline_exceeded` 表示已开始执行的 HTTP 全文搜索在合作式
  检查点超过 5 s 执行期限（`retryable=false`），与未开始排队的 `503 busy`
  区分；这是服务端主动中止本次 worker 执行，不是上游网关故障。错误码已加入
  `error.schema.json`。
- 未知的额外 query 参数为向前兼容而忽略（`GET /api/v1/file/blame`、
  `GET /api/v1/file/diff`、`GET /api/v1/file/find`、
  `GET /api/v1/files/basename`、`GET /api/v1/files/basename-prefix`、
  `GET /api/v1/symbols/name-prefix`、`GET /api/v1/symbols/location`、
  `GET /api/v1/symbols/details` 与
  `GET /api/v1/symbols/name-substring` 例外：这些路由拒绝任何未知/预算参数，
  见 §4.3、§4.4、§8.14、§8.2、§8.3、§8.4、§8.5、§8.8）；
  改变检索/身份语义的已知 filter 仍严格校验。`/api/v1/health`、`/api/v1/snapshots`、`/api/v1/capabilities`
  是当前 loaded process state 接口，不要求 snapshot pin；其余快照数据接口
  支持并用 `snapshot_id` 校验，`stats` 是前端 bootstrap 的未 pin 入口。

## 2. `GET /api/v1/stats`

返回 `snapshot_id`、`generation`、`files`、`indexed_files`、`symbols`、
`refs`、`languages[]`（按文件语言计数的 `id`/`files`，单位是文件而不是
occurrence）、`coverage`（按 origin 的覆盖/uncovered 文件数、跳过的 SCIP
文档）以及 `build`（`version`、完整 `commit`、`dirty`/`unknown`、
`index_format`）。`build.commit` 只来自构建时 checkout 的 git HEAD；外部
`OPENXREF_BUILD_COMMIT`/`OPENXREF_BUILD_DIRTY` 覆盖被忽略，CI 注入
`GITHUB_SHA` 与 checkout HEAD 不一致时构建直接失败；无 git 的 source bundle
显式为 `unknown`（unverified），不会伪造 SHA；`dirty` 按
`git status --porcelain` 计算（包含未跟踪文件）。
这里的 `build` 是**当前运行的 binary**，不是索引 builder。索引 builder 身份
与 extractor 版本记录在 generation `manifest.json`（`builder`、
`extractor_version`），不通过 `stats` 暴露。

**机器可验证固定快照统计/语义覆盖契约（#195）**：上述既有
`GET /api/v1/stats` 200 响应由闭集 Draft 2020-12
`docs/api/schemas/stats-response.schema.json` 及 OpenAPI
`GET /api/v1/stats` path 定义（path set 12→13，仅文档化既有路由，不新增
route/CLI/MCP/Web/health/snapshots/transport/索引格式/查询策略）。顶层闭集
字段为 `snapshot_id`、`generation`（均为当前加载内存 generation 且相等）、
`build`（闭集 4 字段 `version/commit/dirty/index_format`；`commit` 为完整
40/64 位小写 hex 或 `unknown`、`dirty` 为 `true`/`false`/`unknown` 且
`commit=unknown` 时强制 `dirty=unknown`、当前 `index_format=22`；是运行中
binary 而非语料 revision）、`files`（固定快照 SQLite `files` 行数）、
`symbols`、`refs`（SQLite 行数/occurrence 数）、`indexed_files`（加载的
固定快照文件 map 数，与 `files` 相等）、`languages`（按 `files.lang` 分组的
`{id, files}`，单位是文件而非 symbol/ref occurrence，`id` 来自编译期 18 语言
矩阵，按 `id` 升序且唯一；空快照允许空数组）、`coverage`（闭集 4 字段）：
`by_origin` 为 `document_coverage` 按 `(origin,state)` 分组的三元组数组，
按 `(origin,state)` 升序且 pair 唯一，`state` ∈ `covered`/`skipped`/`failed`，
**多 origin 可覆盖同一文件，故 `sum(by_origin.count)` 可大于 `files`，不是
唯一覆盖文件数**；`uncovered_snapshot_files` 为 `NOT EXISTS` 任意
`document_coverage` 行的 distinct 文件数；`skipped_scip_documents` 为已加载
generation `manifest.import.skipped`（无 import block 为 0）；`active_origin`
为已加载 generation `manifest.import.origin` 或 `null`。二者来自**已加载
generation 的 manifest.import**，增量构建可继承/合成该 metadata（例如父代
origin-C/skipped=1 的继承代可合成为 origin-A/skipped=0），不应解读为全局
最新或唯一生产者；`origin`/`active_origin` 保留实际合法 import 字符串（含
内部换行/回车由 JSON 转义，不额外禁止）。request 侧只保留既有 `V1Stats { snapshot_id:
Option<String> }`：省略 `snapshot_id` 返回当前加载代；显式值（含空串/空白
包裹/非法 percent 字面量）按字节原样比较、不 trim/不回落/不读磁盘
`CURRENT`，不匹配返回 typed `409 snapshot_mismatch`；handler 无 `RawQuery`
白名单，未知 query 参数被忽略且不 400，重复 `snapshot_id` 返回 typed
`400 bad_request`；没有 query/pin discovery。路由仅注册 GET、无显式 HEAD
405：axum 默认 HEAD 返回 200、相同 `Content-Type`/`Content-Length`、空
body；其他方法 405。真实 Git A/B 固定代、无 SCIP/多 origin/skipped SCIP
fixture、独立 raw Git/SQLite/manifest oracle 与逐项负控见
`tools/test_api_v1_schema.py` 的 `StatsContractHttpSchemaTest`（Rust 回归见
`crates/xref-server/tests/api_v1.rs`）。

## 2.1 `GET /api/v1/health`
请求不要求 snapshot pin，**HTTP 状态码保持 200**（就绪失败也返回 200，不改成
503/剔除 liveness）。旧顶层字段保持兼容：`status`、`liveness`、`readiness`、
`ready`、`overloaded`、`snapshot_id`、`loaded_generation`、`workers`、
`active_jobs`、`available_workers`、`queue_timeout_ms`、`build`；新增
`failed_checks`（始终为数组）与 `admission`（结构化进程内准入遥测）。

就绪（readiness）判据：

- 已加载 snapshot 的 `index.sqlite` 存在、可打开读取且长度与加载时一致
  （失败项 `snapshot_sqlite`）；
- manifest 中每个 content pack 文件存在、可打开读取且长度与加载时一致
  （失败项 `content_pack:<id>`）；
- 配置了 `--static-dir` 时，`index.html` 与 `build-info.json` 存在且可读
  （失败项 `static:index.html` / `static:build-info.json`）；
- 连接池至少有一个空闲只读连接（失败项 `connection_pool`）。

就绪时：`status="ok"`、`readiness="loaded_snapshot"`、`ready=true`、
`failed_checks=[]`；任一失败时：`status="degraded"`、
`readiness="degraded"`、`ready=false`、`failed_checks` 列出失败项，`liveness`
仍为 `"ok"`。磁盘/文件检查结果按短 TTL（1 秒）缓存，避免高频探针反复 stat；
连接池耗尽不缓存、立即反映，TTL 后磁盘状态变化也会反映。`overloaded` 按
`active_jobs >= workers || available_workers == 0` 判断，消除 permit 已取走
但 `active_jobs` 尚未自增的窗口。设计上有意让过载也表现为 `ready=false`
（而非仅 `overloaded=true`）：上游探针用 `liveness` 决定是否重启，用
`ready=false` 决定暂不服务；自动化探针必须按 `failed_checks` 的稳定命名前缀
分类，不能解析自由文本：

- 瞬时/可退避（过载）：精确值 `connection_pool` 表示无空闲连接，应退避重试/
  限流，不应视为持久损坏；
- 持久资源问题（摘流量/告警/修复文件）：`snapshot_sqlite`、
  `content_pack:<id>`、`static:index.html`、`static:build-info.json`（按
  `:` 或前缀匹配 `<category>:<detail>`）。`content_pack:` 后缀是已加载
  manifest pack 的原始 opaque id（loader 不要求 safe component；空 id、内嵌
  JSON 转义 CR/LF 均可能合法出现，重复 pack 引用失败时保留多重性；四个固定
  失败项 `connection_pool`/`snapshot_sqlite`/`static:index.html`/
  `static:build-info.json` 各最多出现一次，因为生产每个固定项最多 push 一次），
  探针按前缀识别，不能当自由文本猜测。`snapshot_id`/`loaded_generation` 也只
  要求非空且精确相等，不额外禁止 loader 接受的 CR/LF 等字符。

`queue_timeout_ms` 是实际生效的 admission 排队超时，来自
`OPENXREF_QUEUE_TIMEOUT_MS` 的 `clamp(1, 300000)`（未设置或非法值时
默认 10000ms）；公开默认 HTTP endpoint 只能输出 `1..=300000`。
私有 `cfg(test)` 注入不属于该默认 HTTP 契约。

该端点仍是 liveness + 已加载 snapshot/静态目录可读性 + admission telemetry，
不检查磁盘 CURRENT 是否推进、资源配额或所有 origin 是否完整。

`admission` 无查询文本、无路径、无 snapshot 内容，字段为 `AdmissionStats`：

- `queue_entries_total`：进入 admission 等待的 `run()` 次数；`waiting_now`：
  当前等待 permit 的请求数；`available_permits`：当前空闲 permit 数；
  `in_flight_now`：持有 permit（从准入到释放）的请求数。
- `queue_acquired_total`：获得 permit 的次数；`queue_wait_ms_total/max`：
  这些成功获准请求的排队耗时（从进入 `run()` 到获得 permit）。
- `queue_timeouts_total` / `queue_timeout_wait_ms_total/max`：超过
  `queue_timeout` 返回 typed `busy` 的次数与等待耗时；排队超时不会启动
  blocking work。
- `queue_cancelled_total` / `queue_cancelled_wait_ms_total/max`：等待 permit
  期间 future 被 drop/abort 的次数与等待耗时；同样不会启动 blocking work。
- `queue_closed_total` / `queue_closed_wait_ms_total/max`：等待时 semaphore
  已关闭（shutdown）的次数与等待耗时。
- `executions_never_started_total`：已获得 permit 但 blocking work 未开始的
  次数（连接池取连接失败，或 runtime 在任务执行前取消）；不计入执行耗时样本。
- `executions_started_total`：取到连接后、调用闭包 `f` 前实际开始执行的次数；
  `executing_now` 取自 `/health` 同一 `active_jobs` gauge。
- `executions_finished_total` = `executions_succeeded_total` +
  `executions_errored_total` + `executions_panicked_total`；成功/typed error/
  panic（闭包内 `catch_unwind` 区分后重新 unwind）分别计数。正常/错误/other
  route 口径不变。
- `search_cancelled_executions_total`（#179）：已开始执行的 `GET /api/v1/search`
  在共享取消标记下于下一个实际合作检查点退出、回收 worker/lease/permit 的
  独立计数；不计入 success/error/panic/finished，不冒充 504 或内部错误。
  `search_cancelled_before_start_total`（#179）：已准入（取得 permit/lease）
  但 worker 在开始 heavy search 前观察到取消请求的独立计数；它不增加
  `executions_started/finished/succeeded/errored/panicked`、不计执行耗时，
  也不计入 `search_cancelled_executions_total`。早期检查在合法 pin/limit/query
  结构验证之后进行，因此错 pin 409、非法 query 400 以及已过期 deadline 的
  504 优先级保持不变；合法请求在验证通过且 deadline 未过期时直接退出，
  不启动候选规划/posting/扫描。排队等待期 future 被 drop 仍只计入既有
  `queue_cancelled_total` 且不启动 blocking work。当前 `axum::serve`/hyper
  HTTP/1 transport 在 peer FIN 时无论完整断连还是合法半关闭都会 drop handler
  future，无法确定区分二者；因此生产 `/api/v1/search` 不把该 ambiguous drop
  绑定为取消（保持既有行为），这两个计数仅在确定性测试 / 未来能明确观察
  stream reset 的 transport 触发；typed limitation 与最小 transport 方案见
  `docs/search-client-disconnect-cancellation.md`。
- `execution_ms_total/max`：仅统计已结束的真实执行耗时；与排队耗时分开。
  连接获取时间不计入执行耗时，由 `in_flight_now` / `never_started` 反映。
- **连接归还先于 permit 释放**：`run()` 的 admitted lease 在 success / typed
  error / panic unwind 路径都先将 pooled searcher/store 归还连接池，再释放
  admission permit（并在 permit 对下一次准入可见前递减 `in_flight_now`）。
  因此持有 permit 的请求不会因为前一个请求“permit 已释放但 store 尚未归还”的
  顺序窗口而得到内部 `500 {"code":"internal","error":"no idle connection"}`
  错误；`executions_never_started_total` 仍只反映真正未开始的已准入调用
  （例如外部占用连接或 runtime 在执行前取消），不用于隐藏该错误。
  确定性单测覆盖 success/error/panic 三支的 store-before-permit 顺序 hook 与
  legacy permit-before-store 负控（`cargo test -p xref-server --lib`）；公开
  并发压力脚本 `tools/bench-reader-pool-ownership.py` 与
  `tools/test_bench_reader_pool_ownership.py` 验证真实 Git/TCP 固定 pin
  并发请求下 `no idle connection` 与 `never_started` 消失且计账守恒。
  公开实测归档见 `docs/data/reader-pool-ownership-173.results.json`：
  baseline `9a4e727` 在 2-core/4-core 6400 GET 与 4-core 12 个合成报告中
  复现 `no idle connection` 500/never_started；candidate `623e1cd` 0 HTTP500、
  0 never_started、2/4-core 各 6400 HTTP200、4-core 12/12 报告 passed、
  mixed_heavy 保持 96 partial/light 各 132 success、零重试/伪 busy。
  独立冻结 Git raw blob 精确响应 oracle（含 ordered hits、byte/UTF16 坐标、
  [1,5) 四行 file 响应与全部固定字段）复核见
  `docs/data/reader-pool-ownership-173.oracle-recheck.json`；原归档
  `docs/data/reader-pool-ownership-173.results.json` bytes/测量保持不变。
- 时间均为基于 `Instant` 的单调毫秒（向下取整），不是 wall-clock；`*_max`
  是进程生命周期最大值、无 reset/窗口，`*_total` 速率需外部两次采样差分；
  本端点不提供 histogram/分桶。
- 客户端断开时，已开始的 blocking closure 会继续跑完并按最终结果（成功/
  错误/panic）与耗时计账，不提供执行期强制取消。
- 采样限制：所有字段是独立 relaxed atomic，`admission` 不是一致性快照；并发
  更新时可能短暂观察到例如 `queue_acquired` 与 `executions_started` 不一致、
  `executions_finished` 与 `executing_now` 跨事件错位，或 max 与 total 的代际
  差，不能用差值做精确配额判断。
- **#197 契约 formalize**：该既有路由的 OpenAPI 路径与 Draft 2020-12 响应模型
  为 `docs/api/openapi-v1.yaml` + `docs/api/schemas/health-response.schema.json`；
  `tools/test_api_v1_schema.py` 的 `check_health_data_semantics` 独立校验闭集
  顶层/admission 字段、`failed_checks` 合法稳定名/前缀（仅
  `connection_pool`、`snapshot_sqlite`、`content_pack:<id>` 前缀（后缀 opaque，
  允许空/CR/LF 且允许重复真实诊断；四个固定项各最多出现一次）、
  `static:index.html`、`static:build-info.json`，不接受未知自由文本）、
  `snapshot_id == loaded_generation`（非空精确相等，不额外限制 CR/LF）、
  `ready/status/readiness/liveness` 耦合、
  `overloaded == (active_jobs >= workers || available_workers == 0)`、
  `workers 1..=64`、`active_jobs/available_workers 0..=workers`、
  `queue_timeout_ms 1..=300000`、
  `admission.available_permits == available_workers`、
  `admission.executing_now == active_jobs`、`admission.in_flight_now <= workers`
  与 build 运行时 provenance（version/commit/dirty/index_format=22，与
  capabilities/stats/workspace 同进程一致）。静态不变量只约束同一 handler
  局部值可证明的关系；**不**强制独立 atomic 的跨字段守恒/相等（例如
  `available_workers + in_flight_now == workers`、各队列事件总数守恒、
  `executions_finished == succeeded+errored+panicked`、max<=total 等），并发
  合法非原子样本必须被接受。GET 无参数/pin discovery，任意 query 字符串被忽略；
  HEAD 为 axum GET-only 默认 fallback（同 status/headers、空 body，不是 405）；
  既有查询/错误/方法行为与其它路由不变。

## 2.2 `GET /api/v1/workspace`

返回当前加载快照的 workspace/repository 第一层身份与**索引时捕获的不可变源码
provenance**：

- `snapshot_id`、`generation`
- `repositories[]`：`.repo/manifest.xml` 中的项目名 `name`、文件数 `files`、
  `revision`（仅 clean 捕获为完整 commit，否则 `"unknown"`）；本切片新增兼容
  字段 `mount`、`revision_status`、`observed_head`、`dirty`、`reason`、
  `revision_override`、`source_revision`。`revision_override` 始终为 `null`
  或受支持的 local manifest 声明
  `{"source":"local_manifest","form":"extend_project","declared_revision":"..."}`；
  它只是声明元数据，**绝不是** `revision`/`commit`/`observed_head` 的来源，
  实际身份永远取真实 mount HEAD（clean 证明通过时才是 commit）。旧 manifest
  无 `workspace_repositories` 时回退到 `repo_counts()` 且明确标 unknown
  并给 `revision_override=null`；没有 `.repo` manifest 的普通 checkout
  返回空数组
- `selection`（#127）：`xref index --mount <MOUNT>...` 固定快照 manifest
  项目子集捕获时为
  `{"schema_version":1,"kind":"openxref-manifest-mount-subset","mode":"explicit_mounts","selected_mounts":[...],"captured_files":N}`；
  无选择器、legacy 或畸形/不支持的 selection 区块为 `null`。`selected_mounts`
  为规范化排序的 workspace-relative mount 路径（非 project name），与
  `workspace_repositories.repositories[]` 只包含所选 mount 一致；
  `captured_files` 等于诊断与各所选仓 `files` 合计。未选 mount 不进入
  `repositories[]`、可读文件/树/搜索/符号/refs。子集捕获的 `--mount` 规范化、
  最长段边界所有权、集合变化发布/同选集 no-op/旧 generation 不变与负控见
  `docs/source-provenance.md`。
- `source_revision`：保存在该 generation 的 `manifest.json` 中的捕获期区块，
  只读返回，不会读取 live worktree/Git HEAD：
  - `schema_version`: `1`
  - `kind`: `"git"`（根目录本身是普通单仓 worktree 根，包括 `git worktree
    add` linked worktree 的 `.git` gitfile 与 split-layout symlink；#271
    验证 linked root 的每 worktree 实际 HEAD/branch/dirty 独立且共享
    common-dir 对象库时 mount identity 与本条目所属固定 snapshot 仍可区分）
    或 `"directory"`（非 Git 目录）；旧 manifest 无该字段时为 `"unknown"`
  - `status`: `"clean"`、`"dirty"` 或 `"unknown"`
  - `commit`: 完整 Git commit id，**仅当** `status="clean"` 且捕获内容已验证
    与 HEAD tree blob 一致、捕获前后 HEAD 与 `git status` 均未变化且一致时为
    非 null；`dirty`、`unknown` 时一律为 `null`
  - `observed_head`: 捕获时观测到的 HEAD（只是观测值，**不是** 精确 commit
    证明）；HEAD 在捕获中变化或非 Git/旧 manifest 时为 `null`
  - `dirty`: `true`/`false`/`null`
  - `reason`: 人类可读的原因说明（例如 worktree dirty、未跟踪文件进入索引、
    捕获中变化、缺少 HEAD/tree 或旧 manifest）
  - `capture`: 捕获摘要，包含 `captured_files`、`matched_head_blobs`,
    `modified_in_index_count`/`modified_in_index`,
    `untracked_in_index_count`/`untracked_in_index`（进入索引的未跟踪文件），
    `worktree_dirty_count`/`worktree_dirty_sample`、
    `head_before`/`head_after`、`head_changed_during_capture`、
    `worktree_changed_during_capture`、`source_fingerprint`
- 旧 generation manifest 缺 `source_revision` 时仍可读：返回
  `kind=unknown`、`status=unknown`、`commit=null`、`observed_head=null`、
  `dirty=null` 和 legacy reason；不支持的 `schema_version` 同样降级为
  `unknown`，不把 builder SHA 或运行中的 live HEAD 冒充源码 revision
- `runtime_build`：OpenXref 运行 binary 的版本/commit/format，**不是**语料
  revision，也不是索引 builder 身份

成功响应自 #190 起由 `docs/api/schemas/workspace-response.schema.json` 闭集
描述（`snapshot_id`/`generation`/`repositories[]`/`selection`/
`source_revision`/`runtime_build`），OpenAPI 只补既有 `GET /api/v1/workspace`
（path set 10→11，不新增路由/字段）；详细契约与动态 oracle 见 §9.11。

当前 `source_revision` 覆盖普通单仓根目录与非 Git 目录（含 #271 真实验证的
`git worktree add` linked worktree gitfile 根：独立 HEAD/branch/dirty、共享
common-dir 对象库；不记录 branch/common-dir 字段）；`repositories[]` 另覆盖
`.repo` 映射的两个真实本地 Git mount（按 mount 区分同名项目、manifest 有版本
元数据 `workspace_repositories`、按 mount 固定捕获期 commit；#271 验证两个
linked worktree 作为相对 mount 同时捕获、A/B/C 固定 pin 与同 OID 错 root 拒绝），
以及 `.repo/local_manifests/*.xml` 中单一受支持形式
`<extend-project name="..." revision="..."/>`
对单个已存在且名称唯一项目声明的 revision override（独立记录于
`revision_override`，不冒充实际 commit；主 manifest 声明仍不入身份/不泄漏）。
标准 repo root manifest stub 与 include 根解析（#126：入口一次判定标准
`.repo/manifests/` 布局或旧相对 include 布局；标准模式下所有 include 只从
manifest root 解析不回退子文件目录，旧相对布局仅在无 `.repo/manifests` 时
保留；多级 include、symlink 逃逸拒绝）以及固定快照 manifest 项目子集捕获
（#127：`xref index --mount <MOUNT>...` 按规范化 workspace-relative mount
路径选择，完整 manifest 最长段边界所有权先于过滤，空/未知/歧义/非法路径
fail closed，集合变化发布新代且旧代固定可读）已支持；AOSP 全量多仓、完整 repo manifest 方言（groups/
remote/default revision/`remove-project` 等）、`remove-project`/`<project>`/
`include` local override、远端同步、repo filter、嵌套 worktree 和历史导航仍不在本切片。
请求可带
`snapshot_id`；不匹配返回 `409 snapshot_mismatch`，与其它快照 API 一致。更详细的
抓取与证明规则见 `docs/source-provenance.md`。

## 2.3 `GET /api/v1/snapshots`

`GET /api/v1/snapshots`（既有路由；#241 仅 formalize OpenAPI GET、Draft
2020-12 `snapshots-response.schema.json` 与独立 semantic checker/真实
Git/磁盘目录/TCP oracle，不改生产行为、默认/retained/CLI/MCP/Web/schema/
索引格式、管理/GC/deletion/hot-switch 或其它路由）是只读的**活的磁盘
manifest catalog**与固定已加载 generation 身份的并列展示，不是
publication/readiness/reader/GC 证明：每次 GET 重新读取 `index_dir/CURRENT`
与 `index_dir/generations` 目录及每个 `manifest.json`，不检查全部包/SQLite/
实际 readiness，不做 live filesystem 原子快照，也不承诺 bounded catalog
scan。`index_dir` 来自已加载 searcher，不按请求换代。

- **无 extractor / query 忽略 / HEAD / 方法 / admission**：路由无
  `ApiQuery` extractor，也无 pin/limit/revision/filter 参数；GET query 文本
  被忽略（含常规 extra、重复 key、空/错 `snapshot_id`、编码或 malformed
  percent 形式；异常 URI 本身仍限于实际 HTTP parser），不是严格白名单，
  也不能以 `path` 选择其它目录。HEAD 保留既有 GET fallback：`get()` 无显式
  HEAD handler，HEAD 实际执行 GET handler（共享 admission）并返回同
  status/Content-Type/Length 的空 body（磁盘 catalog 变化后长度同步变化）。
  其它方法 405（`Allow: GET,HEAD`）。GET/HEAD 经既有 shared admission
  `run()`：饱和/排队超时 503 `busy` `retryable=true` 且 `Retry-After: 1`；
  `internal` 500 为已声明 sanitized error mapping（如无法解析 index
  directory），本地不伪造不可达内部故障；错误 envelope 为闭集
  `{error,code,retryable}`。
- **成功 200 闭集 6 字段**：`snapshot_id, loaded_generation,
  current_generation, current_known, catalog_complete, snapshots`。
  `snapshot_id` 与 `loaded_generation` 同为已加载快照身份
  （`Searcher::snapshot_id()`/`generation()` 在源码中同值，schema/helper
  强制相等），是实际 loader 可证的非空安全组件（UTF-8 scalar，非 `.`/
  `..`，无 `/`、`\`、`:`、NUL；合法 LF/CR/空白 generation 保持原样
  untrimmed）。
- **CURRENT 独立读取**：`current_generation` 为独立 `fs::read_to_string(
  index_dir/CURRENT)` 成功读取 UTF-8 后经 Rust `trim()` 且非空的结果，否则
  `null`；`current_known` 当且仅当 `current_generation` 非 `null`。
  `current_generation` 可为任意 trimmed 非空字符串（包括不安全组件、`/`、
  `\`、`:`、NUL、未知 generation、无对应目录/行或内部空白），不得添加
  不存在的安全组件限制/default 回退；CURRENT 不存在、空、纯空白、坏
  UTF-8、目录/unreadable 均 `null`/false 且不影响 `catalog_complete`。它不
  意味着对应目录存在/合法/compatible/loaded，也不强制存在匹配行。
- **`catalog_complete`**：严格 bool；当且仅当 `generations` 的
  `read_dir` 迭代及每个 entry 的 `manifest.json` 读取和 JSON 解析遍历均
  未遇到错误时为 true。`generations` 缺失/非目录、entry 迭代错误、缺失/
  不可读/坏 JSON/目录占位 `manifest.json` 均置 false 并跳过该 entry；其余
  可解析 entry 仍返回，且每行自身 flag 与 `catalog_complete` 独立。正常空
  catalog 为 true；false 不意味着其余行 invalid；true 不承诺 catalog 一致
  性、有效性、持久可读、loader 验证或所有 published entries verified。
- **`snapshots` row 精确 13 字段**：`generation, manifest_generation,
  manifest_matches_directory, status, created_ms, files, symbols, refs,
  format, format_compatible, builder, current, loaded`。
  - `generation` 为目录 entry `file_name().to_string_lossy()`，仅受最小单个
    目录项文件名约束：非空、非 `.`/`..`、不含 `/` 或 NUL；反斜杠/冒号/控制
    字符/空白/LF/U+FFFD 等任意 UTF-8 仍合法（**不是** loader safe ID 的同
    域，不能套 safe-component 限制）；POSIX 不同非 UTF-8 名字可投影为同一
    U+FFFD 字符串，不强制 uniqueItems/唯一 loaded/current，schema/helper
    允许重复行。
  - `manifest_generation` 为 manifest JSON 中 `generation` 的字符串值，否则
    `""`；`manifest_matches_directory` 为字面相等；`status` 当且仅当相等为
    `discovered`，否则 `invalid`。
  - `created_ms/files/symbols/refs/builder` 为对应 manifest 字段的原始
    serde_json `Value` 投影：缺失/null、可解析非标准 manifest、错误类型
    （数字字符串/object/array/bool/primitive root）均保持真实原值，不伪造
    成全部合法 builder metadata，也不强行 coerce 为整数/字符串。锁定
    serde_json 将 lexical integer token `-0` 解析为 f64 `-0.0`（保留 float
    类型与负号，不是 int 0）；普通 `0` 保持 int 0，`-0.0` 保持 float -0.0；
    helper/oracle 严格区分类型与 signed zero，不用宽松 numeric equality
    掩盖。
  - `format` 为 `manifest["format"].as_u64()`：严格无符号整数
    `0..=u64::MAX` 或 `null`（负/小数/float/字符串/bool/object/array/
    primitive root -> `null`，不 coerce）；普通 lexical `0` -> 0，lexical
    `-0` 按 serde_json 为 f64 `-0.0` -> `null`，`-0.0` -> `null`。schema
    保留 JSON Schema 数值等价标准（可能接受 wire 上 `22.0`），independent
    helper 严格拒绝非 int/float/bool，且生产不会把 `22.0` coerced 成 22。
  - `format_compatible` 当且仅当 `manifest_matches_directory` 为 true 且
    `format == 22`（锁定 `INDEX_FORMAT`）；匹配目录的 format 22 但畸形
    manifest 仍只代表该投影，不代表完整 loader 验证通过。
  - `current` 为 `generation` 与顶层 `current_generation` 字面相等（当前
    null 时全 false）；`loaded` 为 `generation` 与 `loaded_generation` 字面
    相等；可零行匹配，也可真实无 loaded/current 行（CURRENT 未知或 loaded
    manifest 不可读），loaded 不保证出现在目录且不触发换代。
  - 排序：`created_ms.as_i64().unwrap_or(0)` 降序，再按 `generation` UTF-8
    byte 升序（Rust str 比较；Python code point 序等价）。`as_i64()` 仅接受
    严格 signed i64 `i64::MIN..=i64::MAX`；`u64 > i64::MAX`、float/小数、
    null/bool/string/object/array 等均按 key 0；负 i64 小于 0，正 i64 大于
    0。相同排序 key（含重复 lossy generation 或同 created/投影）相对顺序
    不保证；helper 只拒绝可证明的 key 递减/升序错误，不发明 tie order。
- **schema/helper/oracle**：`check_snapshots_data_semantics` 强制闭集 shape、
  UTF-8 encodability、safe loaded 身份相等、row generation 最小单文件名
  约束（无 slash/NUL、非 dot/dotdot，允许 backslash/colon/control/U+FFFD）、
  current Rust-trim/known 耦合、status/flag/format compatibility、严格 u64
  format/非 coerce、lexical `-0`/`-0.0` 严格 float/signed-zero 类型、重复行
  允许、created_ms 排序关系；`snapshots_disk_oracle` 独立列目录、解析原始
  `manifest.json`（`parse_int("-0")` 特判为 `-0.0`，普通 `0` 为 int，
  `-0.0` 为 float）与 CURRENT bytes，重算全部 6 顶层字段与每行 13 字段，
  用严格 JSON 类型/符号比较（bool/int/float 区分、canonical row 保留
  `-0.0`）与磁盘状态对拍。本地 helper 不能
  从响应单独证明遗漏/替换或并发文件系统状态；真实测试比较前后固定目录/
  Git/index 指纹，并用独立 oracle 拒绝本地 flag/status/format/order 变异及
  局部可接受的行替换/遗漏；不声称跨并发原子读取。
- **测试与限制**：`tools/test_api_v1_schema.py` 的
  `SnapshotsContractHttpSchemaTest` 覆盖 OpenAPI/schema/info 与 schema 负控、
  真实 clean Git A/B/C（服务加载 A，CURRENT B/C move 与未知长字符串、
  原始 manifests/DB/Git 行计数与 commit oracle、query 忽略字节一致、HEAD
  fallback 实际执行、其它方法 405、旧 health/workspace/file 路线仍读 A、
  全量只读指纹）、合成可解析畸形 manifest（缺失/broken JSON/坏 UTF-8/
  entry 错误、read_dir 缺失/非目录、primitive root、format 边界/类型、
  created_ms i64/u64/非整数、24 行同时间 lex tie、builder/files 等原
  Value 投影、raw bytes lexical `-0`/`0`/`-0.0` 负零对拍与排序、CURRENT
  空/缺失/坏UTF8/目录/未知/非安全含 NUL/nested/child）、真实 loaded/current
  无行（复制 index 删除 loaded manifest 与 CURRENT）、POSIX lossy 文件名
  重复投影及真实 POSIX `has:colon\slash\x01\uFFFD` 目录名（最小单文件名
  约束而非 loader-safe ID）、以及真实 payload 的语义/排序/替换/遗漏负控。
  未在本地伪造不可达 timeout/internal 故障；现有 shared admission 503
  mapping 由 OpenAPI 声明与既有 server API tests 的同一 `run()` 路径覆盖。
  所有 fixture 均为本地临时 Git 仓库/index 目录，未导入外部或非授权数据，
  不做漏洞探测；本契约不代表 #42 整体完成。

## 2.4 `GET /api/v1/capabilities`

返回 version/limits/feature negotiation：
`api_version`、`snapshot_id`、`index_format`、`build`、`endpoints[]`、
`limits`（search/search execution deadline/offset/file lines/file symbols/refs/relationships/file history/file blame/file diff/symbols/files/spans）、
`features`（full text、query AST text/path、definition/symbol/file search、file path prefix cursor、refs、relationships、
refs keyset cursor、include、workspace/snapshot catalog、file outline、
file history、file blame、file diff、context batch/context relationships）
以及 `languages[]`。关系端点限额为
`relationship_limit_default=20`、`relationship_limit_max=100`；文件历史限额为
`history_limit_default=20`/`history_limit_max=100`、
`history_commit_scan_default=256`/`history_commit_scan_max=4096`、
`history_output_bytes_default=262144`/`history_output_bytes_max=1048576`，
且 `features.file_history=true`；固定快照 blame 限额为
`blame_max_lines=200`、`blame_max_output_bytes=262144`、
`blame_timeout_ms=5000`（服务端固定、请求不可调），且
`features.file_blame=true`、`endpoints` 包含 `/api/v1/file/blame`；固定配对
diff 限额为 `diff_context_lines=3`、`diff_max_output_bytes=262144`、
`diff_max_lines=2000`、`diff_timeout_ms=5000`（服务端固定、请求不可调），
`endpoints` 包含 `/api/v1/file/diff`，`features.file_diff` 如实反映本进程是否
经 `--file-diff-old-snapshot` 配置了固定快照对（未配置为 `false`，路由返回
`409 file_diff_unavailable`）。启用时 capabilities 还带可选只读字段
`file_diff_pair: { old_snapshot_id, new_snapshot_id }`（仅两个 snapshot ID，
不含本地路径/凭据；未启用时该字段省略），供 Web diff 面板在请求前确认
“能力就绪且当前加载 snapshot 等于 pair 的 new”。
分页历史入口 #84 的 `/api/v1/file/history/pages` 也列入 `endpoints`，
`features.file_history_pages` 如实反映本进程是否经 `--file-history-pages`
显式启用（默认 `false`，路由返回 `409 file_history_pages_unavailable`）；
`limits` 增加 `history_pages_page_size_default=20`、
`history_pages_page_size_max=100`、`history_pages_max_active_sessions=32`、
`history_pages_idle_timeout_ms=300000`、
`history_pages_max_lifetime_ms=1800000`、
`history_pages_commit_scan_limit=256`、
`history_pages_output_bytes_limit=262144`（程序化构造可注入等效测试上限，
capabilities 报告生效值）。详见 §4.5。
精确 basename 查询 #87 的 `/api/v1/files/basename` 也列入 `endpoints`，
`features.file_basename_top_k=true`，`limits` 增加
`basename_limit_default=20`、`basename_limit_max=100`（固定库默认/上限，
请求不能扩大；路由始终只读当前已加载快照）。详见 §8.2。
basename 前缀查询 #90 的 `/api/v1/files/basename-prefix` 也列入 `endpoints`，
`features.file_basename_prefix_top_k=true`，`limits` 增加
`basename_prefix_limit_default=20`、`basename_prefix_limit_max=100`（既有
`file_basename_top_k`/`basename_limit_*` 保持不变）。详见 §8.3。
固定快照符号名前缀查询 #103 的 `/api/v1/symbols/name-prefix` 也列入
`endpoints`，`features.symbol_name_prefix_top_k=true`，`limits` 增加
`symbol_name_prefix_limit_default=20`、`symbol_name_prefix_limit_max=100`
（既有 `symbol_search`、`symbols_limit_max=500` 等字段保持不变）。详见 §8.4。
固定快照单身份位置查询 #105 的 `/api/v1/symbols/location` 也列入
`endpoints`，`features.symbol_location_by_id=true`；既有 `symbol_search`、
`symbol_name_prefix_top_k`、`symbols_limit_max` 等字段保持不变。详见 §8.5。
固定快照符号名子串查询 #109 的 `/api/v1/symbols/name-substring` 也列入
`endpoints`；`features.symbol_name_substring_top_k` 如实反映本进程是否经
`--symbol-name-substring` 显式 opt-in（默认 `false`，路由返回
`409 symbol_name_substring_unavailable`）；`limits` 增加
`symbol_name_substring_limit_default=20`、
`symbol_name_substring_limit_max=100`、
`symbol_name_substring_max_bytes=4096`、
`symbol_name_substring_scan_rows=4096`（独立单游标扫描上限，不随 K 或无关
符号数扩大）；顶层 `symbol_name_substring` 对象给出 `enabled`、
`loopback_only=true`、`scan_row_budget=4096`、
`covers_large_index_full_scan=false` 与 `limitation` 说明（4096 行有界单游标
扫描不是大库全量字面搜索，`budget_exhausted` 为部分结果，不能当成“查无此
符号”）。既有字段保持不变。详见 §8.8。
固定快照全限定符号精确查询 #119 的 `/api/v1/symbols/name-qualified` 也列入
`endpoints`；`features.symbol_name_qualified_top_k` 如实反映本进程是否经
`--symbol-name-qualified` 显式 opt-in（默认 `false`，路由返回
`409 symbol_name_qualified_unavailable`）；`limits` 增加
`symbol_name_qualified_limit_default=20`、
`symbol_name_qualified_limit_max=100`、
`symbol_name_qualified_max_bytes=4096`、
`symbol_name_qualified_scan_rows=4096`（同名等值扫描上限，不随 K 或无关
符号数扩大）；顶层 `symbol_name_qualified` 对象给出 `enabled`、
`loopback_only=true`、`scan_row_budget=4096`、
`covers_large_index_full_scan=false`、
`outcome_after_budget_exhausted="unknown"`、
`missing_qualification_metadata_is_not_no_match=true` 与 `limitation` 说明
（4096 行之后未知，`budget_exhausted` 为部分结果，`missing_qualification_metadata`
不是无匹配；现有索引只有 `idx_symbols_name(name)`、没有 `(name, container)`
复合索引，不是全库/复合索引限定名搜索）。既有字段保持不变。详见 §8.10。
固定快照递归后代目录 Top-K #123 的 `/api/v1/tree/descendants` 也列入
`endpoints`；`features.tree_descendant_top_k` 如实反映本进程是否经
`--tree-descendants` 显式 opt-in（默认 `false`，路由返回
`409 tree_descendant_unavailable`）；`limits` 增加
`tree_descendant_limit_default=20`、`tree_descendant_limit_max=100`、
`tree_descendant_max_bytes=4096`；顶层 `tree_descendant` 对象给出
`enabled`、`loopback_only=true`、`query_work_note` 与 `limitation`，如实说明
查询为一次有界下界二分 + 至多 K+1 次路径检查，二分探测可能触及无关路径、
顺扫可能多检查一次不匹配边界，预处理（`dir_paths_sorted`）只在快照构建时
做一次、不在每次 HTTP 请求重复。既有字段保持不变。详见 §8.12。
固定快照整文件单行字面查找 #156 的 `/api/v1/file/find` 也列入 `endpoints`，
`features.file_literal_find=true`，`limits` 增加
`file_find_limit_default=20`、`file_find_limit_max=200`、
`file_find_needle_max_bytes=4096`、`file_find_path_max_bytes=4096`、
`file_find_scan_budget_bytes=8388608`（固定 8 MiB 逻辑源字节预算，请求参数
不能提高）；顶层 `file_literal_find` 对象给出 `enabled`、`endpoint`、限额
与 `outcomes=["complete","truncated","budget_exhausted"]`、`bytes_read_note`
（`bytes_read` 是已验证完整 UTF-8 前缀的逻辑字节数，不是 OS 物理 I/O 或
CPU 重复访问计数）与 `limitation`。既有字段保持不变。详见 §8.14。
固定快照单字面全文可恢复分页 #315 的 `/api/v1/search/literal` 也列入
`endpoints`，`features.literal_fulltext_cursor=true`（始终存在的固定能力），
新增顶层闭集 detail 对象 `literal_fulltext_cursor`（`enabled`、`endpoint`、
`http_only_opt_in=true`、`retained_router_supported=false`、`limit_default=100`、
`limit_max=200`、`literal_max_bytes=4096`、`cursor_max_bytes=4096`、
`cursor_version=1`、`response_bytes_max=2097152`、
`budgets_caller_adjustable=false`、完整固定 #314 `budget` 七项、
`outcomes=["exhausted","has_more","budget_exhausted"]`、五项 `cursor_binding` 与
`limitation`）；`limits` 76 项不新增 key（预算只在该 detail 中公开，请求参数
不能放宽），不宣称 retained/CLI/MCP/context/Web 支持。详见 §8.15。
固定快照符号名前缀可恢复续页 #319 的 `/api/v1/symbols/name-prefix/pages` 也列入
`endpoints`，固定 `features.symbol_name_prefix_pages=true`，新增顶层闭集 detail
对象 `symbol_name_prefix_pages`（`enabled`、`endpoint`、`http_only_opt_in=true`、
`retained_router_supported=false`、`limit_default=20`、`limit_max=100`、
`prefix_max_bytes=4096`、`cursor_max_bytes=4096`、`cursor_version=1`、
`response_bytes_max=2097152`、`outcomes=["exhausted","truncated"]`、五项
`cursor_binding`、16 项 `work_fields`、`candidate_rows_max_formula="limit+1"` 与
`limitation`）；`limits` 仍 76 项不新增 key，旧 `/api/v1/symbols/name-prefix`
Top-K 五字段响应与 #228 caps 逐字保留，不宣称 retained/CLI/MCP/context/Web
支持。详见 §8.16。
固定快照单目录历史 #93 的 `/api/v1/directory/history` 也列入 `endpoints`，
独立 `features.directory_history=true`，`limits` 增加
`directory_history_commit_scan_default=256`、
`directory_history_commit_scan_max=4096`、
`directory_history_output_bytes_default=262144`、
`directory_history_output_bytes_max=1048576`（与单文件 `history_*` 限额分开，
请求不能超过硬上限）；既有 `file_history`/`file_history_pages`、`history_*`
及其它 capability 字段保持不变。详见 §4.6。
固定快照单目录历史分页 #96 的 `/api/v1/directory/history/pages` 也列入
`endpoints`，`features.directory_history_pages` 如实反映本进程是否经
`--directory-history-pages` 显式启用（默认 `false`，路由返回
`409 directory_history_pages_unavailable`）；`limits` 增加
`directory_history_pages_page_size_default=20`、
`directory_history_pages_page_size_max=100`、
`directory_history_pages_max_active_sessions=32`、
`directory_history_pages_idle_timeout_ms=300000`、
`directory_history_pages_max_lifetime_ms=1800000`、
`directory_history_pages_commit_scan_limit=256`、
`directory_history_pages_output_bytes_limit=262144`（与 #84 文件分页的独立
session store/容量/TTL/预算分开，程序化构造可注入等效测试上限，
capabilities 报告生效值）。详见 §4.7。
#262/#266 的多仓单授权 mount 文件历史
`GET /api/v1/file/mount-history` 是**显式 opt-in** 的独立路由（嵌入方程序化
构造函数，或 CLI `xref serve --mount-history-root MOUNT=ABSOLUTE_LOCAL_ROOT`
显式授权且仅 loopback）：默认 router、默认 CLI `serve()`（无
`--mount-history-root`）、retained 适配器、Web/MCP 均不注册、不启用、不宣称
支持；本路由不改变默认 `endpoints`/`features`/`limits` 或上述所有 capability
字段（显式 CLI 实际注册后仅新增该端点与 `mount_file_history` feature（不新增 limit/detail），
且绝不把配置的绝对 root 回显给 HTTP，也不改变 §4.2 的单根
`GET /api/v1/file/history` 契约/行为。详见 §4.8。

`languages[]` 是权威的按语言能力矩阵：`id`、`name`、`extensions`、
`filenames`（精确文件名优先于扩展名）、`l0_search`、`l1_parse`、
`l1_xref`、`l2_import`、`l2_verified_producer`、`render_highlight`、`notes`。

**机器可验证发现/有效限额契约（#193）**：上述既有 `GET /api/v1/capabilities`
200 响应由闭集 Draft 2020-12 `docs/api/schemas/capabilities-response.schema.json`
及 OpenAPI `GET /api/v1/capabilities` path 定义（path set 11→12，仅文档化既有
路由，不新增协议版本/能力/生产路由或 CLI/管理 API/watcher 行为）。顶层闭集字段为
`api_version`、`snapshot_id`、`index_format`（当前 `INDEX_FORMAT=22` 的
`const`）、`build`（仅 `version/commit/dirty` 三字段；`build` 是运行中二进制而非
语料 revision：`commit` 限完整 40/64 位小写 hex 或 `unknown`，`dirty` 限
`true`/`false`/`unknown`，`commit=unknown` 时必须 `dirty=unknown`，已知 commit
无法判定 dirty 时仍可 `unknown`，拒绝 CR/LF；顶层 `index_format` 与
`/api/v1/workspace.runtime_build`、`/api/v1/stats.build` 同值）、`endpoints`
（固定 37 项唯一列表，含 `/api/v1/search/literal`、`/api/v1/symbols/name-prefix/pages` 与 #286/#293 路由；列入不等于启用）、
`limits`（76 项，mount/symbol/literal 路由不新增顶层 limit key：61 项编译期固定
`const` + 15 项运行时效值，schema 强制静态 clamp 范围：`search_execution_deadline_ms`
`0..u64::MAX`；两组分页历史各自 `page_size_default`/`page_size_max` `1..=100`、
`commit_scan_limit` `1..=256`、`output_bytes_limit` `1..=262144`、
`max_active_sessions`/`idle_timeout_ms`/`max_lifetime_ms` `>=1`（上界
`u64::MAX`，不把默认写死）；`page_size_default <= page_size_max` 由独立
semantic checker 校验）、`features`（35 项：28 项固定 `true` + 7 项编译期/
显式 opt-in 动态布尔，含 `relationship_neighborhood=true`、
`literal_fulltext_cursor=true` 与 `symbol_name_prefix_pages=true`）、
`symbol_name_substring`、`file_literal_find`、`refs_exact_path`、
`symbol_name_qualified`、`tree_descendant`、`literal_fulltext_cursor`（闭集固定
预算/limits/cursor-binding 说明，永不宣称 retained/CLI/MCP/context/Web）、
`symbol_name_prefix_pages`（闭集固定 page/prefix/cursor/response limits、outcomes、
cursor_binding、16 项 work_fields、candidate_rows_max_formula、limitation，
retained_router_supported=false）、`languages`
（固定 18 行 L0/L1/L2 能力矩阵），以及仅当 `features.file_diff=true` 时存在的
`file_diff_pair`（`{old_snapshot_id,new_snapshot_id}`，独立 semantic checker
强制 `new_snapshot_id == snapshot_id`）。`features.{symbol_name_substring_top_k,
symbol_name_qualified_top_k,tree_descendant_top_k}` 与对应顶层对象 `enabled` 必须
一致；`features.file_diff` 与 `file_diff_pair` 存在性一致。handler
`v1_capabilities(State(st))` 不接 query 也不做 pin discovery：任意 query（含
`snapshot_id=wrong`/空值、未知字段、非法 `%ZZ`）都被该路由忽略并返回同一 200
文档；`snapshot_id` 始终是当前内存已加载 generation（含 `--snapshot` 只读加载
的 retained A），不读/不改磁盘 CURRENT、不选择其它 generation、不返回 409
`snapshot_mismatch`。该路由只注册 GET，无显式 HEAD 405：axum 默认对 HEAD 运行
同一 handler 并去掉 body（200、相同 Content-Type/Content-Length、空 body），
其他方法返回 405；响应不泄漏本地路径/凭据/CORS allowlist/`file_diff_pair` root。
`limits.search_execution_deadline_ms` 报告实际生效执行期限（默认 5000；公开
`router_with_workers_and_limits` 的期限注入仅程序化构造可注入，capabilities 报告
实际注入毫秒值（亚毫秒向下取整为 0，超过 u64 毫秒饱和为 `u64::MAX`），不新增
CLI 选项）；两个分页历史 limit 组同样报告实际生效 store 值（默认值即上文生产
值，程序化注入的 clamp 后有效值如实上报，schema 静态范围与独立 semantic
checker 的 `default <= max` 共同约束）。真实 CLI/TCP 与独立 oracle/负控见
`tools/test_api_v1_schema.py` 的 `CapabilitiesContractHttpSchemaTest`（含独立
semantic checker、clean checkout runtime build oracle、真实 payload 协调负控），
程序化有效限额注入与真实 HTTP 见
`crates/xref-server/tests/capabilities_contract.rs`。

`l2_import="external-scip"` 表示通用 SCIP importer 可以接受该语言的
document，不表示项目内置 producer；`l2_verified_producer` 当前对所有语言都是
false，真实 scip-clang/scip-java 验证见 docs/scip-real-validation.md。检测到某语言不等于它有 L1
parser：Kotlin 只做 L0；Go/Shell/Make/Blueprint 等目前 text-only；
TypeScript 与 TSX 使用不同 grammar 和不同语言 id。`render_highlight` 表示
viewer 有可用 grammar（Kotlin 复用 Java fallback）。该字段是编译期能力声明，
不表示某个语料已经覆盖所有语言。

## 3. `GET /api/v1/search`

请求：`q`、`limit`（服务端上限 200）、`offset`、`snapshot_id`、`mount`（#273）、
可选 `scope_evidence`（#309 opt-in 字面值仅 `1`）。未带 `scope_evidence=1`
时保持既有路径、响应 shape（8 字段，不回显 scope）、默认 `limit=100`/`offset=0`、
clamp/错误优先级及字节行为完全不变（含 #273 mount-scoped 请求）。

**显式可选 `mount` selector（#273，仅 HTTP）**：

- `mount` 出现时必须字面非空、是固定快照
  `workspace_repositories.repositories[].mount` 中一个规范相对 mount 的精确
  身份；仅做一次 form/percent decode（`+`→空格、`%2B`→字面`+`、`%25`→字面
  `%`、Unicode 百分号编码，无二次 decode），不 trim、不做 Unicode 规范化或
  大小写重写、不解析 project name/glob/regex/子目录。合法空格、Unicode、`+`、
  字面 `%2B`/`%` 等 mount 均可精确选择。
- 指定 `mount` 时顶层必须显式提供字面非空 exact `snapshot_id`：缺失/空串为
  400 `bad_request`；非空但不等（含前后空白、`CURRENT`、旧代 pin）为既有
  409 `snapshot_mismatch`，且 pin 错误优先于 mount 语义检验；不读 CURRENT、
  不跨代 fallback、不静默忽略参数、不把 scoped 请求降级为未筛选。
- scoped 请求（存在 `mount` 参数）在进入 worker/admission 前严格检查 query：
  解码后重复的 `mount`/`snapshot_id` key（含百分号编码变体）以及任一 pair 的
  畸形 percent 编码或非法 UTF-8 均为固定 400 `bad_request`。无 selector 的
  请求保持既有解码/验证政策（未知额外参数继续忽略）。
- 共享 HTTP search core 直接调用 #272
  `Searcher::search_in_mount_with_checkpoint_and_budget`（非 HTTP 后置过滤），
  在 mount ownership 过滤后的候选集上复用既有排序、`offset<=10000`、`limit`
  clamp `1..=200`、全局 top-K、UTF-16 渲染、全扫/截断计数与执行期限；空/非法/
  不可用 selector 在候选内容读取前拒绝。`MountOwnedSearchError::DeadlineExceeded`
  仍映射既有 504 `search_deadline_exceeded`（`retryable=false`、无
  `Retry-After`），取消指标/路径不变。
- typed 错误映射（闭集 error envelope，固定安全 message，不回显 selector、
  宿主绝对路径或 manifest metadata 内部内容）：

| 条件 | HTTP status | code |
|---|---|---|
| 空/非规范 mount、重复 decoded mount/pin、scoped 畸形编码/UTF-8、缺/空 pin | 400 | `bad_request` |
| 未知 mount 或 mount 不在捕获的 `selected_mounts` 内 | 404 | `not_found` |
| 快照无显式 workspace mount catalog（普通单仓/legacy/unknown） | 409 | `mount_search_catalog_unavailable` |
| catalog/selection 元数据畸形/不支持/无法安全判断归属 | 409 | `mount_search_catalog_unsupported` |
| 显式 `snapshot_id` 非空但不精确匹配（含 `CURRENT`/旧代/padded） | 409 | `snapshot_mismatch` |
| 执行期 cooperative deadline 耗尽 | 504 | `search_deadline_exceeded` |

- 默认 router 与 opt-in retained 固定代 adapter 复用同一
  `V1Search`/`v1_search_in_with_deadline_and_cancel` 与 shared core；retained
  显式 pin 选择对应驻留代后在其捕获内容内按同一 selector 查询，保留读者/lease/
  队列 ownership、HEAD GET fallback 与 #182 h2c 取消语义。未带 #309 opt-in 时
  范围仅 HTTP selector：响应 schema 不新增字段，不新增 context item 字段、
  MCP tool、CLI、query-language `repo:`、远程 federation、部署/GC/全树或权限扩展；
  #273 本身不新增
  Web UI，#275 的 Web 薄接入仅消费既有 `GET /api/v1/workspace` 与本接口，见下方
  #275 小节，不改变本 HTTP 契约。

**显式 opt-in h2c 逐流取消（#182）**：默认 HTTP/1 传输与上述行为不变；仅当
`xref serve` 显式传入 `--h2c-search-cancel` 且绑定 loopback 时，服务器以
HTTP/2 prior-knowledge (h2c) 监听，只有该模式下的 `GET /api/v1/search` 会在
真实 per-stream `RST_STREAM(CANCEL)` 时复用 #179 合作取消核心（复用独立
`search_cancelled_before_start_total`/`search_cancelled_executions_total` 与
`queue_cancelled_total`、#173 lease 顺序与 #56 503/504 规则）；FIN/SHUT_WR/EOF/
GOAWAY、其他 stream reset 与非 CANCEL reset 不会取消。非 loopback 启动被拒绝；
其他 route 无取消。该模式另带固定保守传输资源上界（32 活跃连接、每连接
`MAX_CONCURRENT_STREAMS=16`、全局 32 stream 响应 slot、2s 未完成 preface
握手超时、2s 流控容量等待无进展 idle 上限；超限在进入 handler 前拒绝，
idle timeout 以 `INTERNAL_ERROR` reset 释放 slot 而非 CANCEL）。详见
`docs/h2c-search-stream-cancel.md`。

**执行期限（#56）**：该全文搜索路径从 worker 实际开始执行起有合作式执行期限，
默认 `DEFAULT_SEARCH_EXECUTION_DEADLINE_MS=5000`（#193 起公开程序化构造
`router_with_workers_and_limits(..., Some(Duration))` 可注入覆盖该值，不新增
CLI 选项；capabilities 报告实际生效值；与 admission
队列等待的 `OPENXREF_QUEUE_TIMEOUT_MS` 分开；未进入 worker 的排队超时仍返回
`503 busy`）。候选规划完成后（含空候选路径）及返回成功前也检查期限，每个候选文件开始前和每次 regex match 迭代之间同样检查；期限
耗尽时搜索在检查点停止并返回 typed `504 {"code":"search_deadline_exceeded",
"retryable":false}`，不返回 partial hits，也不依靠外层响应 timeout 伪造终止；
504 在本路径表示服务端主动中止本次执行，不是上游网关故障。
单个 regex 调用与候选 posting 求值本身不可抢占（会在下一个检查点停止）；仅
HTTP 全文搜索接入该期限，CLI `xref search` 与其它 route 不变。`/api/v1/capabilities`
的 `limits.search_execution_deadline_ms` 暴露实际生效值（默认 5000；程序化
`router_with_workers_and_limits` 注入期限时报告注入的毫秒值，不新增 CLI 选项）；
admission 复用既有
`executions_started/finished/errored`、`active_jobs` 与 `queue_timeouts`
计数证明 started worker 结束及未开始请求超时。测试：
`crates/xref-index/src/search.rs` 单测 `search_checkpoint_deadline_stops_mid_scan_and_normal_search_is_unchanged`
（确定性第 4 检查点停止于第 2 个文件、`candidate_files=5`、正常结果不变）；
server 单测 `search_deadline_checkpoint_stops_worker_recovers_slot_and_preserves_normal_result`
与 `search_queued_request_times_out_before_start_and_slot_recovers`（1 worker
slot 恢复/轻请求成功，未开始排队请求 503 `busy` 且 `executions_started` 不增）；
真实 HTTP `crates/xref-server/tests/search_deadline.rs` 覆盖 504 JSON +
`active_jobs=0`/轻 file 请求/默认期限结果与 `full_search_json` 对拍。复现：
`cargo test -p xref-index --lib search_checkpoint_deadline`、
`cargo test -p xref-server --lib search_`、
`cargo test -p xref-server --test search_deadline -- --nocapture`。

`lang:typescript` 保持旧的语言族语义，同时匹配 `.ts` 和 `.tsx`；
`lang:plain-ts` 只匹配 `.ts/.mts/.cts`，`lang:tsx` 只匹配 `.tsx`。其它语言
filter 仍是精确匹配。CLI 和 HTTP 共用同一 evaluator。

返回：`hits[]`（`path`、`kind`、`text`、`start_line`、`start_character`、
`end_line`、`end_character`、`start_byte`、`end_byte`、`highlight_start?`、
`highlight_end?`）、`candidate_files`、`scanned_files`、`full_scan`、
`truncated`、`complete`、`next_offset`。未带 `scope_evidence=1` 时（包括
`mount`）不改变该闭集 8 字段响应 shape，也不额外回显 scope；带
`scope_evidence=1` 时见下方 #309 小节，返回闭集 9 字段并新增由 evaluator
实际解析得到的 canonical `mount` 证据。

#273 测试与实跑：`crates/xref-server/tests/search_mount_selector.rs`（真实
Git/.repo 多 mount A/B 固定 SHA、raw `git show` blob/UTF-16 CRLF/non-BMP/
Unicode case-folding 有限 superset 与短 literal 全扫 oracle、SQLite 路径归属
对拍、默认/retained 真实 TCP parity、旧驻留代 pin、错误/解码/重复/畸形矩阵、
零 deadline 504 与 early precheck 优先级）；`crates/xref-server/src/lib.rs`
单测 `mount_scope_early_cancel_precheck_preserves_pin_selector_and_deadline_priority`；
`tools/test_api_v1_schema.py` 的 `SearchMountHttpSchemaTest` 真实 TCP schema/oracle
与 OpenAPI 断言；既有 `api_v1`/`retained_http_search`/`context_search`/
`search_deadline`/h2c cancel/CLI/MCP 回归保持。

### #309 可选响应 scope 证据（`scope_evidence=1`，仅 HTTP）

- **opt-in 字面值与必填条件**：仅当 raw query 含 decoded key `scope_evidence`
  时进入新分支；该值在一次严格 form/percent/UTF-8 decode 后必须精确等于
  `1`（`scope_evidence=1` 或 `%31`；空值/`0`/`true`/`null`/`01`/畸形编码/
  重复 decoded key 含 `%73cope_evidence` 变体均为请求级 400 `bad_request`
  且在 admission/candidate 读取前拒绝）。opt-in 分支使用闭集严格 query
  whitelist：`q`/`snapshot_id`/`limit`/`offset`/`mount`/`scope_evidence`，
  未知 query 参数与重复 decoded known key 在该分支为 400；未带 opt-in 的
  旧请求（unscoped、#273 mount-only、#275 Web）保持原未知/畸形 query 政策、
  8 字段响应逐字段与字节行为完全不变。
- **必填与错误优先级**：必须同时提供显式非空 exact `snapshot_id` 与显式
  非空 `mount`。HTTP 错误优先级为：raw query strict 校验（闭集 whitelist、
  一次 form/percent/UTF-8 decode、未知参数/重复 decoded key/畸形编码，以及
  opt-in 字面值不是精确 `1`）400 → 显式 pin 缺失/空 400，非空但不精确匹配
  pin（含 padded/`CURRENT`/旧代）409 `snapshot_mismatch`（字面值 400 在 pin
  之前，因此错 pin + `scope_evidence=true` 为 400；错 pin + 合法
  `scope_evidence=1` + 非法 offset 或 unknown mount 为 409）→ opt-in 下缺/空
  mount 400（仅 opt-in 分支执行；未 opt-in 时空/非法 mount 延后到 selector
  阶段）→ `limit` clamp `1..=200`（永不因大值报错）→ `offset` hard bound
  `0..=10000`（`offset>10000` 返回 400 `bad_request`，先于 selector/catalog/
  selection，opt-in 与未 opt-in 的 #273 路径一致）→ #273 原 selector/catalog/
  selection 错误（空/非规范 mount 400、未知/未选中 mount 404、legacy/unavailable
  或 unsupported catalog 409）→ query parse/deadline 等既有语义。early cancel
  precheck 保持同一结构顺序（pin → opt-in 校验 → limit clamp → offset bound
  → selector → query → deadline）。HTTP fail 路径（400/404/409/504/500）绝不
  返回成功 scope 证据或伪造 `mount`。
- **响应闭集 9 字段**：成功 200 使用新闭集
  `docs/api/schemas/search-scope-response.schema.json`：原 8 字段
  `snapshot_id/hits/next_offset/complete/truncated/candidate_files/scanned_files/
  full_scan` 语义与数值与同 pin/同 mount 非 opt-in 响应逐字段相等，仅新增
  `mount`（evaluator-resolved canonical mount literal：由 #272
  `search_in_mount_with_checkpoint_and_budget_and_scope` 返回的 validated
  catalog slot 原字面值，不是 HTTP 外层 echo 请求参数）。**空命中**
  （`hits=[]`）、`complete=false`/`truncated=true`/`next_offset` 后续页、
  literal 短查询 full scan、regex、无 finite candidate 等所有成功 200 都
  带 `mount`；scope K 被其他 mount 占满 global top-K 时 scoped 结果仍按
  mount 候选返回真实 K 并带证据。不做 post-filter、第二遍扫描、按 hits 推测
  scope、额外源码读取或本地预算重算；成功响应实测 work/counter 仍来自同一
  evaluator，不新增 response `work` 字段。
- **旧响应与新验证器**：旧 8 字段 `search-response.schema.json` 保持原闭集
  不变且继续验证旧/未 opt-in 响应；新 scoped validator 必须拒绝旧响应（正常
  命中、空命中、错 mount、缺字段等均失败），旧 strict validator 也拒绝带
  `mount` 的新 scoped 响应；schema 通过本身不证明 scope 生效，必须结合真实
  evaluator 应用、逐字段 projection parity、raw Git blob/SQLite/UTF-16 oracle
  与 #273 错误矩阵。安全脱敏当前历史中的直接父提交可重建真实旧 binary：同
  固定 index/pin/mount 的 `scope_evidence=1` 请求仍被旧进程忽略未知参数并按
  #273 selector 筛选，正常命中与空尾页均返回旧 8 字段（等于新 opt-in 9 字段
  去掉 `mount`），且不能通过新 scoped schema；实际旧 8 字段响应与字面旧 shape
  fixture 也保留为负控，不假称旧 binary 具备新证据。
- **范围/回归**：仅既有 `GET /api/v1/search` 的 opt-in HTTP 响应证据；不新增
  endpoint/capability 位/feature/limit、不改 #273 默认/未 opt-in/Web
  (#275)/context/MCP/CLI/索引格式/权限；默认与 retained 固定代 router 共用
  同一 `V1Search`/`v1_search_in_with_deadline_and_cancel` 与 shared core，
  保留 admission/queue/lease/HEAD GET fallback/#182 h2c cancel/deadline 504。
- **测试**：`crates/xref-index/tests/mount_owned_search.rs` 新增
  `evaluator_resolved_scope_returns_canonical_mount_without_extra_work`（新库
  方法返回 resolved scope 的 canonical mount，outcome/error 与既有方法一致）；
  `crates/xref-server/tests/search_mount_selector.rs` 新增
  `scope_evidence_opt_in_real_tcp_default_retained_schema_pages_errors_and_deadline`
  （真实 Git A/B `.repo` 多 mount/Unicode/+/%/nested/sibling、默认+retained
  TCP 对拍、旧 8 字段相等、空命中/后续页/regex/full scan/global top-K 负控、
  strict query/重复 decoded key/缺 mount/pin/错 pin 优先/unknown/unselected/
  legacy catalog 错误矩阵、compound-invalid（limit clamp、offset hard bound 先于
  selector、错 pin 与字面值/offset 的不同优先级、未 opt-in parity）、zero deadline
  504 无证据、HEAD GET fallback）；
  `tools/test_api_v1_schema.py` 新增 `SearchScopeEvidenceSchemaContractTest`、
  `check_search_scope_data_semantics` 与 `SearchMountHttpSchemaTest` 真实 TCP
  opt-in oracle/pages/错误/旧响应负控；`docs/api/openapi-v1.yaml`、
  `docs/api/schema-contract.md`、本文件与 `docs/mount-owned-search.md` 同步。

### #275 Web 全文搜索显式 mount selector（薄 UI 接入，仅 Full 模式）

本票只把 #273 已验收的 `GET /api/v1/search?mount=` 接入既有 Web 全文搜索
（`web/src/main.ts` / `index.html` / `style.css`）；不新增/修改后端 HTTP、查询语言、
索引、预算、context/MCP/CLI 或其它 Web 搜索模式，也不把其它模式伪装成 repo filter。

- **Workspace 发现**：仅 Full 搜索视图需要时发送一次
  `GET /api/v1/workspace?snapshot_id=<当前 loaded snapshot 一次编码>`（文件/目录
  permalink 初始加载不触发直到使用 Full）；严格核验响应 `snapshot_id` 与
  `generation` 字面等于当前固定快照，`repositories[]` 每条 `mount` 为规范非空
  workspace-relative 字面路径（非空、无 NUL/控制字符/反斜杠、非绝对、无空/`.`/`..`
  段、无 `:`、<=4096 UTF-8 字节、无重复）；`selection` 非 null 时仅接受合法
  `openxref-manifest-mount-subset`/`explicit_mounts` 且 `selected_mounts` 按 **UTF-8
  字节字典序**严格升序（`TextEncoder`+`compareUtf8Bytes`，与 Rust 后端一致而非 JS
  UTF-16；BMP `U+E000` 先于 supplementary `U+10000`）、无重复且精确等于 repositories
  mounts 顺序；乱序/重复 payload 被拒绝而不是排序重写；selector 只显示捕获的
  selected_mounts。同名 project 用
  `mount — name` 区分，option value 是精确 mount 字面量。普通单仓、legacy/unknown、
  无可用 catalog、畸形/重复/不支持 metadata、workspace 404/409/500/网络失败或错
  `snapshot_id`/`generation` echo 时 selector 隐藏（不提供不可用选项，不误称可筛选），
  不阻塞/破坏原未筛选搜索。晚返回/失败 workspace 只影响 selector，不重跑搜索、
  不改 URL/结果；旧 pin/旧 discovery 晚返回被 sequence/pin 校验丢弃。
- **默认 All mounts 与原行为**：默认 `All mounts` 保持原未筛选 Full 请求
  (`q/limit=100/offset/snapshot_id`，无 `mount`)、原响应/显示/meta/空结果/URL/
  history/permalink/结果点击/旧单仓/stale snapshot 409/busy 503 行为。仅用户显式
  选择 mount 且 `mode=full` 时首次提交与 Load more 附加
  `mount=<encodeURIComponent(原文 mount)>` 与 exact `snapshot_id`，一次编码保留空格、
  Unicode、`+`、字面 `%`/`%2B`（`+`→`%2B`、`%2B`→`%252B`，无二次编码）；不从
  project name/文件路径猜 mount，不对未筛选响应做 post-filter。
- **会话/竞态/scope 校验**：搜索会话捕获 exact pin/query/mode/mount，Load more 复用
  同一组值；切换 mount 重置 offset/结果并使旧首次/续页/workspace 响应失效。
  跨 pin/history 恢复校验精确 `snapshot_id`、catalog 与 captured selection；缺失/空
  `snapshot_id`、pin 不匹配、无 catalog、mount 不在 catalog/selection 时显示
  `.search-mount-unavailable`（`role=alert`，含 `No unscoped fallback` 说明）且发出
  零个 `/api/v1/search` 请求。Full scope 明确区分四态：显式 All mounts（null pending/
  unresolved）、pending（scoped URL 异步验证 catalog）、verified（selectedMount）与
  unresolved（失败需显式选择）。bootstrap/`applyUrlState` 接收 scoped URL 的同步阶段
  （第一个 await 前）即建立 pending scoped intent（requested literal mount/pin/query/
  URL state/navigation epoch/token），验证期间 selector 隐藏并显示
  `.search-mount-pending` 占位；Full submit/Enter（原 query 或编辑草稿）/retry/自动
  触发/Load more/切回 Full 均零 `/api/v1/search` 且保持 URL/pin/scope；catalog 完成后
  按 token+epoch 原子转 verified（仅一次原 query 的已验证 scoped 请求）或转
  unresolved。无 query 的 scoped Full URL 在 bootstrap 同样保留 URL 并走同步校验/
  pending 占位或可交互 unresolved，不清 URL 留下孤儿 pending；合法 mount 验证后首次
  用户查询正常 scoped 搜索，unknown/empty/missing pin/wrong pin 经显式 clear 回普通
  欢迎页后首次查询为一次 unscoped。导航到无 file/dir/query/mount 的纯 Full 欢迎 URL
  （如 Back 回空 `/`）会明确失效 pending/unresolved token 并清 scope，旧 scoped
  验证晚到不复活，欢迎页新查询恰一次 unscoped；应用内 File→Full 切换仍保留已验证
  scope。普通未筛选 URL 的晚 workspace discovery 仍允许正常 All mounts 搜索；
  晚响应不得覆盖更新后的 mode/Back/Forward/clear/mount 意图。
  恢复失败/scoped catalog 409/404 记录独立 unresolved scoped intent（requested
  literal mount/pin/query/reason/URL state/navigation token），不等同于显式 All
  mounts；unresolved 状态下 Full submit/Enter（含编辑草稿）/retry/自动触发/切回 Full
  均保持提示与 URL、零 `/api/v1/search`（从其它视图切回 Full 恢复原 scoped URL 与
  提示），Back/Forward 恢复失败 URL 重新建立提示；只有显式
  `.search-mount-unavailable-clear`/`.search-mount-error-clear`/`#search-mount-clear`
  （`Search all mounts (unscoped)` / `Clear mount scope`）或选择已验证合法 catalog
  mount 才清除/替换 intent（bootstrap pin 不匹配时显式 clear 导航到无 pin/mount URL
  的 unscoped 页面；已加载当前 snapshot 时为 in-app unscoped 搜索，仅发一次未筛选
  请求）。显式切到非 Full 模式仍发无 mount 的其它模式请求但不解除 Full pending/
  unresolved。不静默 fallback；`409 snapshot_mismatch` 仍保持既有全局 snapshot
  changed/Reload，503 busy 保持原 inline 错误行为。
- **URL/history 最小新增参数**：scoped Full URL 新增 `mount=<literal mount>` 并同时
  带 exact `snapshot_id`（例如 `?q=needle&snapshot_id=<pin>&mount=<mount>`；full 的
  `mode` 仍省略），URLSearchParams 一次编码；原无 scope URL 不加参数。刷新/直接
  链接/浏览器 Back/Forward 执行同一 scope 校验；history 恢复 scoped 搜索只恢复第一页
  （Load more 仍在内存，不写 URL）。其它搜索模式 selector 隐藏、URL/请求永不带
  `mount` 或 scope，不显示 scope banner；显式切回 Full 复用内存中已选 mount 并重新
  显示/发 scoped 请求（该设计已在 UI/测试/docs 明确），刷新非 Full URL 回到
  All mounts。无 query 的 scoped Full URL 同样保留 `mode=full`/`snapshot_id`/`mount`
  并等待 pending 校验（不被清成 `/`）；Back 到空 `/` 等纯 Full 欢迎 URL 则清除
  pending/unresolved 与 scope。构造的 `mode!=full&mount=...` URL 忽略 mount、请求
  无 `mount`，显示 `.search-mount-mode-note` 说明以未筛选运行。
- **显示/错误/clear scope**：scoped 结果前显示 `.search-scope`（`data-mount` 精确
  mount），说明仅搜索该 mount 捕获文件且无其他 mount/post-filter；`truncated` 或
  `complete=false` 显示 `.search-scope-partial`（`truncated` 时附加
  `.search-scope-truncated`）说明 partial/truncated、more available 或 terminal cap；
  scoped 空结果 `.search-scope-empty`：仅 complete=true/truncated=false 显示
  `No matches in mount <mount>`（明确不是完整 workspace no-match）；任何 incomplete/
  truncated 空页显示 `No matches shown in this partial scoped result ... match
  existence is unknown and this is not a complete search`，并明确是否有已验证续页，
  绝不宣称该 mount 无匹配。`#search-mount-clear`（`Clear mount scope`）显式回到
  All mounts 未筛选。scoped 404/400 或 409 `mount_search_catalog_unavailable`/
  `mount_search_catalog_unsupported`/404 unknown mount 显示 `.search-mount-error`
  （`data-http-status`/`data-error-code`、`No unscoped fallback` 与
  `.search-mount-error-clear`），保留已显示结果用于 Load more 错误场景，设置
  unresolved scoped intent 使 Enter/retry 保持错误/URL 零请求，只有显式 clear 或
  选择有效 mount 才继续；不自动 fallback、不误报 snapshot changed。
- **#313 Web 显式 mount Full 搜索 scope 证据校验**：仅补齐现有 Web Full 入口的
  窄契约，不修改 HTTP evaluator、不新增 endpoint/capability、不改变其它搜索模式/
  catalog discovery/自动换代逻辑。显式 mount Full 首屏与 Load more 每次都在原
  `q/limit/offset/snapshot_id/mount` GET 后追加字面 `scope_evidence=1`（全部参数
  仍精确一次编码，保持空格/Unicode NFC/NFD/`+`/字面 `%`/`%2B`）；`All mounts`
  明确不发送 `mount` 或 `scope_evidence`，旧 8 字段响应与流程（含 Load more）逐字节
  不变。每次合法显式动作只发原有的一次 search GET，无重复/probe/fallback/自动重试/
  清 mount/换 pin。显式 scoped 响应必须先 fail-closed 校验闭集 9 字段
  `snapshot_id/mount/hits/next_offset/complete/truncated/candidate_files/scanned_files/
  full_scan`：返回 `mount` 必须为规范字面 mount 且字面等于原请求、`snapshot_id`
  字面等于原 pin；`hits` 长度 <= 请求 limit 且每条为闭集 11 字段 hit（UTF-8 字符串、
  非负安全整数坐标、null/非负 highlight），path 必在返回 mount 的精确 `/` segment
  boundary 下，若已有 pin 匹配的 catalog 还验证最长 segment ownership（不新增探测/
  请求、不浏览器后过滤/补造 mount/重复 evaluator）；同时校验 `scanned_files <=
  candidate_files`、非空 hits 要求 `scanned_files > 0`、`complete=true` 要求
  `truncated=false && next_offset=null`、`truncated=true` 要求 `complete=false`、
  数字 `next_offset` 仅允许非空 hits、`<=10000` 且精确等于 `请求 offset + hits.length`；
  合法的空 `next_offset=null` 且 `complete=false/truncated=true` 尾页（500/501
  per-file cap）仍接受并如实显示 partial/truncated/no Load more。非 JSON/HTML 200、
  旧 8 字段（即使实际正确按 mount 过滤的 normal/empty/partial）、缺/null/错/非规范
  mount、错 pin、额外/缺字段、错误 hit shape/计数/offset 均不得渲染该页或声称
  scoped/empty/complete/no matches：首屏失效不提交 results/count/offset/Load more；Load more 失效不追加任何行、
  不改变已验证页计数/offset/partial 状态，保留先前已验页。失败显示 typed
  `.search-scope-evidence-error`（`role=alert`、`data-error-code=
  search_scope_evidence_unavailable`、`data-http-status=502`、`data-requested-mount/
  pin/query`、`data-failure-kind=first-page|continuation`，明确 `No unscoped fallback`）
  并保留 pin/mount/q/URL，提供 `.search-scope-evidence-retry`（同 pin/mount/q/offset
  再发恰一次 scoped GET，含 `scope_evidence=1`）与 `.search-scope-evidence-clear`
  （仅显式点击才发恰一次 unscoped GET 并清 URL scope）。`.search-scope`（带
  `data-mount`/`data-snapshot`）、`.search-scope-empty`、`.search-scope-partial` 均只
  由实际返回且已验证证据驱动：完整空页保留原 `No matches in mount <mount>` 文案，
  任何 incomplete/truncated 零命中页只显示 partial/unknown 文案（明确是否提供已验证
  续页，不宣称 mount 无匹配；partial 空结果提示亦不以“剩余匹配”作确定性断言）。保留 #275/#302 `viewEpoch`/`searchSeq`/取消/selection
  及 pending/unresolved mount 的 URL/history/focus 生命周期，晚到 success/error 按
  当前 URL/epoch gate 丢弃，缺 pin 不自动选择当前快照。
- **测试与限制**：hermetic mock 浏览器测试 `web/tests/web-mount-search.spec.ts`
  （24 项，`npm run test:ui`，fe 单测/模拟）与真实 Git 多 mount A/B/subset/unsupported/
  plain/Unicode subset 固定 pin + 真实 TCP `xref serve` + 真实 Chromium
  `web/tests/web-mount-search-real.e2e.ts`（11 项，已加入 `playwright.real.config.ts`，
  CI package job 运行）分别验证上述行为；真实测试用独立 `git show` raw blob oracle
  对拍固定 pin 行/坐标、global top-K 被其它 mount 占满时 scoped 仍返回真实结果、
  Load more 分页、点击打开路径/UTF-16 坐标、特殊字符 mount 一次编码、真实浏览器
  Enter 控制与显式 clear 正控、真实 Unicode subset fixture（BMP `U+E000` 与
  supplementary `U+10000`、CLI 显式 `--mount`、真实 workspace UTF-8 排序、两个合法
  scoped URL 恢复且仅搜各自结果、乱序/重复 payload 负控拒绝）、真实 gated workspace
  响应的 pending scoped intent（合法/未知 mount Enter/草稿/mode 切换/Back-Forward、
  零 unscoped、释放后一次 scoped 或失败提示、显式 clear 恰一次 unscoped、普通未筛选
  URL 晚 discovery 正常搜索）、空 Full URL 生命周期（正常 UI 选 mount 搜索→reload
  scoped URL 并 gate 真实 workspace→等待 pending→浏览器 Back 回空 `/` 在 gate 中及
  release 后均不复活旧 scope，新查询恰一次 unscoped；无 query 合法 scoped URL 保留
  URL/pending 且首次查询一次 scoped；unknown/empty/missing pin/wrong pin 无 query URL
  显示可交互 unresolved、Enter 零请求、显式 clear 后首次查询一次 unscoped）、乱序
  发现/首屏/续页、mode 切换/browser back 和实际 HTTP 请求审计（无隐式 fallback、
  cookie 或跨 pin/snapshot 串线）；#313 新增覆盖每页请求记录 `scope_evidence=1`/
  无 fallback/All mounts 旧参数、首屏与 Load more 与同 pin/mount GET
  `scope_evidence=1` 真实响应/DOM 对拍、真实 500/501 per-file cap 尾页空结果
  complete vs truncated 且无 continuation 区别、真实 NFC/NFD 字面 mount 独立精确
  一次编码与 post-capture dirty live 修改不泄漏进固定 pin 搜索、真实 TCP 正确过滤
  但旧 8 字段 wire fixture 的 normal/empty 拒绝（不读取旧敏感历史）、以及全矩阵合成
  负控（非 JSON 200、旧 8 字段正常/空/partial、缺/null/错/非规范 mount、错 pin、
  额外/缺字段、hit shape/数量/offset/计数/ownership、continuation 失败保留先前页与
  显式重试/清除、晚到 success/error URL/epoch gate、complete 空 vs truncated 与
  incomplete 零命中页面精确文案对照且断言不出现确定性 `No matches in mount`）。
  限制：仅 Web Full 全文搜索精确 mount selector，
  不扩展 MCP/CLI/context、其它 file/symbol/refs repo 过滤、全树、远程/部署/权限；
  selector 不是 project name/regex/子目录，不自动 topology 发现，不提供前端
  post-filter；unresolved scoped intent 必须显式 clear/valid mount 才解除，pending
  验证期间不会降级为 All mounts；空 Full URL 导航会显式清 scope，不保留旧 intent。

## 3.1 `GET /api/v1/search/ast`（#59/#71 显式 opt-in 固定排序游标）

最小受限 opt-in 文本/路径 AST 搜索入口；既有 `/search` 请求、响应与行为完全
不变。请求：`q`（`parse_query_ast` v1 语法）、可选 `snapshot_id`、可选 `limit`
（每页 item 数，默认 500、范围 1..=500，越界 typed 400 `bad_request`）与可选
`cursor`（上页 `next_cursor` 的不透明十六进制 JSON 游标）；**不提供** `offset`、
总数保证、相关度排序、符号/文件分页或 UI。仅支持 text literal/phrase 与
`file:`/`path:` 谓词及 `AND`/`OR`/`NOT`；`lang:`/`sym:`/`repo:`/`case:`/
`/regex/` 等不支持字段或语法由 parser 返回 typed `400 bad_request`
（`code="bad_request"`、`retryable=false`，正文含
`invalid query AST (<kind>): ...`，如 `unsupported_field`/`unsupported_pattern`）；
`file:`/`path:` 值不是合法 path regex 时由 evaluator 返回 typed `400 bad_request`
（正文含 `invalid path pattern`），均不静默忽略。语义严格复用
已验收 exact evaluator：text 为大小写敏感 UTF-8 字节字面/短语匹配、非重叠
最左 hits；`AND/OR/NOT` 按文件真值组合，`NOT` 不贡献正向命中；`file:`/`path:`
为文件级大小写不敏感 path regex；path-only / 纯否定 / filter-satisfied OR
分支返回 `files[]` 且 `hits=[]` 的合法文件级命中。

**固定全序与 item 定义**：命中按 `path` 字节升序 → 文件内 hit
`(start_byte,end_byte)` 升序的全序输出；每条 hit 是一个 item，无 hit 的匹配
文件（path-only/否定等）以该 path 的 file-level item 计 1 个 item。每页最多
返回 `limit` 个 item，`files[{path,hits[]}]` 仍按 path 分组（同一 path 的
多个 hit 可跨页拆开；该 path 可能出现在相邻两页），不返回跨页总数保证。
跨页使用 keyset 游标（最后 item 的 `path` + hit 位置 / file item + 续扫位置），
不使用 offset；续页通过已加载快照/候选路径的二分定位与有界分批读取，不重扫
已读文件前缀，不改变显式/默认 origin refs 或旧 `/search`。

返回：`snapshot_id`、`files[]`（每项 `{path, hits[]}`，hit 为半开字节区间与
0-based UTF-16 位置
`{start_byte,end_byte,start_line,start_character,end_line,end_character}`，
hits 按 `(start_byte,end_byte)` 排序去重）、`next_cursor`（无更多/不可续时为
`null`）、`partial`、`exhausted`、`candidate_files`、`scanned_files`、
`full_scan`、`complete`、`truncated`、`partial_reason`。**游标绑定**：`cursor`
含版本 `v=1`、`snapshot_id`、`query_digest`（规范化解析 AST 的 canonical JSON
的 blake3 十六进制 hash，不是原始查询字符串）、`plan_mode`
（`exact_candidates` / `full_scan` / `full_scan_degraded`）、最后 item
`last_item`（`hit` 的 path/start_byte/end_byte 或 `file` 的 path）与续扫
`resume`（`At`/`After` keyset 位置）；`limit` 不绑定（允许续页调整页大小）。
错误均为 typed 且不静默从头开始：游标损坏/非法字段 400 `invalid_cursor`，
版本不支持 400 `unsupported_cursor_version`，换 snapshot pin 409
`snapshot_mismatch`，换 query（AST digest 不符）409 `cursor_query_mismatch`，
当前重算 planner 模式与游标 `plan_mode` 不符（例如预算变化导致降级）409
`cursor_plan_mismatch`。游标内部另含 `file_context`（仅文件内续页时出现）：
保存该文件全量求值得到的参与正向命中文本值集合 `contributing_values`、与之一一
对应的 `contributor_states`（`Next{start_byte,end_byte}` = 已探测到的下一条命中，
`Exhausted` = 已到 EOF）、`resume_start_byte` 及该处 UTF-16
`(start_line,start_character)`。首次完整求值后按完整文本从文件头推进每条 literal
的 leftmost-first 非重叠链，预探测最后输出 key 后的下一条命中/EOF；续页直接用
已探测 states 播种有序归并堆，**不再为未消费的稀疏 literal 每页重扫尾部**；每次
消费命中后从该命中 end 继续本 literal 链并更新 states，过滤
`(start_byte,end_byte) > last_item` 并去重。`file_context` 携带完整文件求值的
正向贡献值，保留 `alpha AND beta` 中 alpha 在游标前、beta 在游标后的真值；
lookahead 命中不消费/不推进其 state，留给下一页。同起点不同结束
`(640,643)→(640,644)`、跨行/重叠匹配均按全序无重无漏。旧字段
`contributor_offsets` 仅作兼容读取且不参与可用性；`contributor_states` 缺失/
长度不符/空/超限仍按优化提示忽略回退整文件求值。UTF-16 位置从游标保存位置按
命中顺序增量推进（不每 hit 从文件头数换行），生成范围数按页上限 + 1 个
lookahead 有界截断。首次进入某文件仍需完整求值以确定文件真值与贡献值；只有
文件内续页走 per-contributor 已探测链续扫。
`file_context` 是优化提示：为空、贡献值超 64 KiB 或与 `last_item`/`resume`
不一致时解码侧忽略它并回退整文件求值（不返回 400），编码侧也不会发出不可用
context；只有游标结构损坏/未知字段/版本不符/错 pin/错 query/错 plan mode
才 typed 拒绝。执行复用保守候选
planner（每次请求使用进程配置预算，默认 `DEFAULT_AST_PLANNER_BUDGET`）与
`CompiledQueryAst`（path regex 编译一次）；有 `MAX_AST_SCAN_FILES=10000`
评估文件硬上限。**执行期限**：共享 HTTP search 5 s 期限在请求进入时（parse/
compile/规划之前）起算并检查，parse/compile 后、规划后、每个文件评估前及
**所有结果返回前（含最后一次评估跨越期限与 cap 提前结束）**都检查，超时返回
typed `504 search_deadline_exceeded`；单次 parse/compile/planner 调用内部不可
抢占（planner 自身有预算），但已过期后不会开始文件扫描或返回计划结果，也绝不
在最后一次评估期间过期后仍以 200 返回。**有界工作**：空精确候选（`files=Some([])`）只做期限检查，
随后直接返回 `files=[]/candidate_files=0/scanned_files=0/full_scan=false/
complete=true`，不查询 `files` 表；有限候选只按候选路径经 `files.path_key`
唯一索引分块批量取 `FileMeta`（每批 ≤256，不物化全表）；`full_scan`（正常或
预算降级）从已加载不可变 snapshot 的 `(path,id)` 排序内存页分批读取
`FileMeta`（每批 ≤256，受期限与扫描硬上限约束），不使用 `Store::all_files()`
全表 SQL 也不做每请求全量排序；已解析 `FileMeta` 直接按快照 content pack
读内容，不再逐文件 SQL 查路径。**预算/分页/期限状态**：
- `partial = next_cursor.is_some()`：本页可续（页 item 上限或
  `MAX_AST_SCAN_FILES` cap 提前结束）；cap 截断同时 `truncated=true`、
  `partial_reason="ast_scan_file_limit_reached"`，续页从 cursor 的
  `resume`/`last_item` keyset 继续，不重不漏（即使本页无匹配也可推进游标）。
- `exhausted = plan.budget_hit`：候选 planner 预算耗尽并降级为全扫描
  （`full_scan=true`、`truncated=true`、
  `partial_reason` 含 `candidate_planner_budget_exhausted`）；与 `partial`
  独立可同时为真（单页装下全部结果时 `exhausted=true/partial=false`；降级且有
  后续页时两者都 true），并可通过携带相同 `plan_mode=full_scan_degraded` 的
  游标续页；绝不把预算耗尽报成 `complete=true`。
- 期限耗尽始终是 typed `504 search_deadline_exceeded`，不返回可用游标；
  `truncated = plan.budget_hit || scan_cap_hit`；`complete = !truncated &&
  next_cursor.is_none()`。**注意：`complete=false` 不等于数据被丢弃或截断**——
  页满但后面还有结果时，仅表示“本页不是全集”，客户端应按 `next_cursor` 续页；
  只有 `truncated=true` 才表示 planner 预算耗尽或 `MAX_AST_SCAN_FILES` cap 造成
  工作截断（cap 仍可通过 `next_cursor` 续页）。
- 页 item 上限只由 `limit` 控制；顺序固定为 path 升序→hit 位置升序，
  不做相关度排序或总数保证。
- **文件内续页工作量**（内部证据计数，不含 planner 工作量、不是耗时基准）：
  单文件 1,200 hits、limit=10 走 120 页时，第 1 页完整求值 1 次并做一次
  per-contributor 下一条探测（evaluator_bytes≥全文、generated_hits=1200）；
  其后 119 页直接复用 `contributor_states`，`evaluator_bytes` 只计该页消费命中
  后推进链的实际扫描字节（≤12 个行跨度，不随页序增长；最后页 < 全文一半），
  `generated_hits` 每页 ≤11（10 个输出 + 1 个 lookahead），UTF-16 前缀遍历量
  每页有界（约 10 行跨度，非累计文件前缀）；1200 hits 与独立 oracle 逐项一致。
  **稀疏 literal 证据**：`hot OR rare`，`"hot filler filling filler\n" × 257/2570`
  文件首或尾仅一行 `rare\n`，limit=31：第 1 页一次性探测 `rare` 的 next/EOF，
  其后每页不再重扫 `rare` 尾部；所有续页 `evaluator_bytes` ≤ 40×hot 行长度、
  `generated_hits` ≤32，完整区间/行列结果与独立枚举一致。

测试：`crates/xref-server/tests/search_ast.rs` 6 项真实 HTTP fixture 用例：
`search_ast_cursor_pages_match_full_oracle_including_over_500_hits_and_boundaries`
用 a.c(3 hit)+big.c(1200 hit，单文件 >500)+z.c(1 hit)+empty.c 与独立 oracle 对拍
全部页面：text 查询 limit=500 走 3 页（跨 a.c→big.c、big.c 中途切页、跨
big.c→z.c）逐项无重无漏；path-only `file:c` limit=1 走 4 个文件 item 逐页对拍
空 hits 与多文件边界；`search_ast_cursor_rejects_wrong_query_pin_plan_and_corrupt_versions`
覆盖等价空白 query 接受（AST digest 归一化）、错 query 409
`cursor_query_mismatch`、错 pin 409 `snapshot_mismatch`、坏 JSON/非 hex 400
`invalid_cursor`、伪造版本 400 `unsupported_cursor_version`、低预算改 plan
mode 409 `cursor_plan_mismatch` 与非法 limit 400；
`search_ast_budget_exhausted_is_distinct_from_partial_and_resumable` 覆盖预算
耗尽单页 `exhausted=true/partial=false` 与 limit=2 三页
`exhausted=true/partial=true` 同存且游标在 degraded mode 下续完 oracle；
`search_ast_http_matches_independent_exact_oracle_and_keeps_legacy_search` 用
测试内独立递归 oracle 核对 11 条 AND/OR/NOT/混合与 path-only 查询、Unicode
`猫` 精确字节/UTF-16 范围、path-only 空 hits、不支持字段/pattern 的 typed
400（正文含稳定 `<kind>`）、非法 path regex 400、旧 snapshot pin 409、legacy
`/search` 响应形状/大小写语义不变与 capabilities；
`search_ast_empty_candidates_do_not_touch_files_table` 在加载后把 SQLite
`files` 表改名，空候选仍返回 `200/complete=true/files=[]`，证明未触达任何
`files` 表查询；`search_ast_candidate_budget_degradation_is_complete_false_but_never_misses`
用低 planner 预算触发 full-scan 降级但结果仍与 oracle 相等且
`complete=false`/`truncated=true`/`partial_reason` 明确。
`crates/xref-server/src/lib.rs` 单测
`search_ast_scan_limit_and_deadline_never_report_complete` 用小 scan cap 直接
触发 `MAX_AST_SCAN_FILES` 语义：返回已评估文件、`complete=false`/
`truncated=true`/`partial_reason="ast_scan_file_limit_reached"`，正常 cap 时全量
`complete=true`；deadline 过期映射 typed `504 search_deadline_exceeded`，且
已过期期限下非法查询也返回 504 而非 parser 400，证明期限覆盖 parse/规划之前。
`search_ast_full_scan_pages_are_sorted_and_scan_cap_is_exact` 用 300 文件
fixture 验证 full-scan 内存分页（跨 256 批）路径排序、全部扫描 `complete=true`
与上限 260 时精确扫描 260/300 且 `ast_scan_file_limit_reached`。
`crates/xref-server/src/lib.rs` 单测
`search_ast_deadline_expiring_during_last_evaluation_returns_504_on_both_paths`
用每次检查递增固定秒数的可注入 fake clock（无 sleep）：有限候选 5 文件 deadline
卡在最后一次评估后、返回前过期 → typed 504（未过期对照 `complete=true`/
`scanned_files=5`）；full-scan cap 分支 max_scan=2 的第 2 个文件评估后、返回前
过期 → typed 504（未过期对照 `complete=false`/`truncated=true`/
`partial_reason="ast_scan_file_limit_reached"`/`scanned_files=2`）。
`crates/xref-index/src/store.rs` 单测
`file_metas_by_paths_uses_path_key_index_and_preserves_input_order` 验证候选批量
查询使用 `path_key` 唯一索引（`EXPLAIN QUERY PLAN` 非 `SCAN files`）、保持
输入顺序且空入参零查询。
`crates/xref-server/src/lib.rs` 单测
`search_ast_scan_cap_cursor_resumes_without_loss_or_duplicate` 用 max_scan=2
验证 cap 截断分 3 页（每页 `partial=true`/`truncated=true`/
`ast_scan_file_limit_reached` 可续、最后页完成）覆盖 5 文件无重无漏；
`search_ast_deep_cursor_pages_keep_per_page_work_constant` 给跨文件深页工作量
证据：300 文件、limit=10，有限候选 30 页每页 `scanned_files` 恒 11（最后页 10），
full-scan（短字面量 `t`，每文件 2 hit）60 页每页 `scanned_files` 恒 6（最后页
5），页 1 与页 11 相同，不随已读页数线性增长；`candidate_files=300` 恒定且
逐 hit 无重。
`search_ast_mid_file_cursor_slices_evaluator_and_bounds_utf16_work` 给文件内
深页工作量证据：单文件 1,200 hits、limit=10 共 120 页；第 1 页完整求值+首探
（`evaluator_bytes≥全文`、`generated_hits=1200`），续页 `evaluator_bytes` 按
各 contributor 链本页实际扫描字节计、每页 ≤12 行跨度且不增长（最后页 < 全文
一半），`generated_hits` 最大 11（10 输出 + 1 lookahead），`utf16_prefix_bytes`
每页有界（≤10 行跨度+命中长度）且不随页序增长；1200 hits 与独立 oracle 精确
一致。`search_ast_sparse_contributor_state_does_not_rescan_tail_each_page` 覆盖
GPT 稀疏夹具 257/2570 行 × rare 头/尾 × limit=31，验证逐页区间/行列与独立枚举
一致且续页不重扫 `rare` 尾部（续页 `evaluator_bytes` ≤40×hot 行长度）。
`search_ast_mid_file_resume_preserves_overlaps_multiline_and_compound_truth`
覆盖同起点不同结束 `(0,2)/(0,3)/(2,4)`、跨行字面短语 `"aa\nbeta"`、以及
`alpha AND beta` 在游标前 alpha/游标后 beta 时 page 2 仍按完整文件真值输出全部
5 hits；`search_ast_oversized_or_empty_file_context_falls_back_without_400`
把游标 `file_context.contributing_values` 人工改成 >64 KiB 或空值后连续翻页不出现
400、回退整文件求值且 30 hits 与 oracle 无重无漏；编码侧不输出超限 context。
`search_ast_cursor_pages_match_oneshot_for_chain_overlap_and_compound_cases`
按集合+顺序与一次查全对拍：`aba OR bab` over `"ababa\nababa\n"`（limit=1/2/3）、
`aa OR a` over `"aaaa\n"`（limit=3）、`gate AND (aba OR bab) AND NOT veto`
（正样本 + veto/无 gate 两负样本）；`search_ast_random_ast_and_corpus_pages_match_oneshot_oracle`
用固定种子 12 文件语料 × 12 随机 AND/OR/NOT/path AST × limit=1/2/5 全部逐页
与一次查全集合+顺序完全一致。复现：
`cargo test -p xref-server --test search_ast -- --nocapture`、
`cargo test -p xref-server --lib search_ast -- --nocapture` 与
`cargo test -p xref-index --lib file_metas_by_paths -- --nocapture`。

`highlight_start`/`highlight_end` 是服务端实际正则命中在 `text` 内的
0-based UTF-16 半开区间，已经处理 snippet 居中截取、省略号和 Unicode。
`null` 表示命中不可见（例如多行匹配被裁掉），此时客户端必须不高亮；不要拿
`q` 在浏览器重新解释词义/大小写。

`complete=false` 表示本地候选/结果上限被触发，不能当成“没有更多命中”。
`next_offset=null && complete=false` 表示硬上限已到（每个 pattern 每文件
500 条，或服务端 offset 上限 10000）；UI 必须明确显示结果不完整并提示收窄
查询，不能显示一个永远点不出下一页的 `Load more`。`complete=true` 才表示
当前查询已枚举完。

### #243 契约 formalize（OpenAPI / Draft 2020-12 schema / 独立语义校验 / oracle 边界）

#243 仅 formalize 既有 `GET /api/v1/search/ast`（不改生产 Rust/AST grammar/
planner/cursor encode/decode、默认/retained/CLI/MCP/Web/index/其它路由或
相关度/regex/symbol/lang/repo 扩展），补充：

- **OpenAPI / schema**：新增既有 path `/api/v1/search/ast`（operationId
  `searchAst`；32 既有 paths → 33），直接 mount GET（客户端选择此独立路径
  即显式 opt-in，**不存在**服务端 enable flag/能力门）；四参数 `q` 必填、
  `snapshot_id`/`limit`/`cursor` 可选（`limit` schema integer 1..=500
  default500），200 引用 `search-ast-response.schema.json`，400 enum
  `[bad_request, invalid_cursor, unsupported_cursor_version]`、409 enum
  `[snapshot_mismatch, cursor_query_mismatch, cursor_plan_mismatch]`、504
  `search_deadline_exceeded`、500 脱敏 `internal`、503 `busy`（`retryable=true`
  + `Retry-After: 1`）；error schema enum 补齐两个 AST cursor 409 code。
  HEAD 保留既有 GET fallback：实际执行 GET handler/admission 并返回同
  status/Content-Type/Content-Length 的空 body（不是 405/零 work）；其它方法
  405 + `Allow: GET,HEAD` + 空 body。
- **实际 query 提取与优先级（真实 TCP 核对）**：`ApiQuery<V1SearchAst>`
  不是 strict raw whitelist：unknown 参数（含重复 unknown、`Q` 等大小写变体）
  忽略；known 字段重复（含一次编码 key 如 `%71=q`）或已知字段 malformed
  为 400 `bad_request`（发生在 handler 前）；form/percent 只解码一次：raw
  `+`→空格、`%2B`→字面 `+`、`%25`→字面 `%`、`%2525`→`%25`、畸形 `%`
  （如 `%2`/`%ZZ`）保留字面字节、非法 UTF-8 percent 字节丢失性解码为
  U+FFFD（200 不返回 400）。缺 `q` 是提取 400；`q=` 是 parser 400
  `bad_request`（`empty_query`）。验证顺序：提取 →
  `check_snapshot`（缺省用 loaded；任意 present raw 字符串含空/纯空白/
  padded 按字节原样比较、不 trim/不回退，错 pin 409 `snapshot_mismatch`）→
  deadline → `limit` 1..=500（默认 500；解码后 usize 接受 ASCII 数字、
  `%2B` 解出的前导 `+` 与 leading zeros；raw `+` 变空格及负号/小数/溢出等
  提取 400；空串提取 400；0/501 handler 400，不 clamp）→ cursor decode +
  cursor snapshot check（400 `invalid_cursor` / 400
  `unsupported_cursor_version` / 409 `snapshot_mismatch`）→ parse/compile
  AST + canonical AST query digest → deadline → conservative planner/plan
  mode（409 `cursor_plan_mismatch`）→ scan/deadline checks → 返回前最终
  deadline check。故错 pin 先于非法 limit/cursor/query；limit 先于 cursor
  decode/query；cursor decode 先于 query parse；parse/compile 先于 query
  digest mismatch。
- **AST v1 语义**：文本 literal/phrase 为大小写敏感 UTF-8 字节子串精确
  匹配、非重叠最左；`file:`/`path:` 为文件级大小写不敏感未锚定 path regex；
  `AND/OR/NOT`（括号与隐式相邻 AND）按文件真值组合，仅精确大写裸词在引号/
  字段外保留；`NOT` 不贡献正向 hit；跨行相邻仍同文件组合；path-only/纯否定/
  双否定/OR filter-satisfied 返回 `hits=[]` 的合法文件级命中；不支持字段/语法
  （`lang:`/`sym:`/`repo:`/`case:`/`/regex/` 等）typed 400 `bad_request`
  且正文含稳定 parser kind；非法 `file:`/`path:` regex 400 正文含
  `invalid path pattern`。不套 legacy `/search` 的 `validate_full_text_query`
  语义/结构校验或大小写语义；仅遵循 AST v1 parser/evaluator 自身限制（如
  `parse_query_ast` 输入 ≤4096 UTF-8 bytes `input_too_long`、嵌套深度 ≤32
  `nesting_too_deep`，evaluator 节点/高度/value 字节上限与 regex 编译错误
  映射 400/500）。
- **成功闭集 11 字段**（`search-ast-response.schema.json`）：
  `snapshot_id,files,next_cursor,partial,exhausted,complete,truncated,
  partial_reason,candidate_files,scanned_files,full_scan`（无 total/offset/
  work/cursor alias）。`snapshot_id` 为已加载安全 generation 组件（非
  `.`/`..`，无 `/`、`\`、`:`、NUL；合法 LF/CR/空白不 trim）。`files[]`
  每项闭集 `{path,hits[]}`，path 非空 literal stored UTF-8 文本，**严格**按
  path UTF-8 bytes 升序且同页 path 分组唯一（同 path hits 可跨页切分，相邻
  页重复出现）；`hits[]` 每项闭集 6 字段 `start_byte,end_byte,start_line,
  start_character,end_line,end_character`：0-based UTF-8 半开字节区间
  （start<end，u64/usize wire 域）与 0-based UTF-16 行/字符位置（u32 wire
  域；`\n` 增行并重置 char，CR 为普通字符，astral 字符计 2 UTF-16 单元；
  `(start_line,start_character) < (end_line,end_character)`）。`hits[]`
  严格按 `(start_byte,end_byte)` 升序去重；允许同起点不同结束、同终点不同
  起点、overlap、跨行、CRLF/no-EOL、跨页同 path；**同一 file row 内同一 UTF-8
  byte endpoint 无论作为任一 hit 的 start 还是 end 都必须映射到同一 UTF-16
  `(line,character)`**（helper 的 per-file `byte_endpoint -> (line,character)`
  一致性 map 覆盖 start/start、end/end、start/end；不套 byte==UTF16 col/宽度
  假设），canonical 重叠/同起点/同终点不同 range 继续合法。helper 还加
  `byte 0 -> (0,0)` anchor，将不同 endpoint 按 byte 升序逐相邻检查**局部可
  实现性**：line 不得倒退；同一未饱和 line 要求字符单调且
  `delta_units>0 && delta_units<=delta_bytes<=3*delta_units`（一个 UTF-16
  unit 占 1..3 UTF-8 bytes，astral 2 units/4 bytes）；`end_character==u32MAX`
  仅跳过同一行真实宽度上界（保留每 unit ≥1 byte 下界）；`line==u32MAX`
  允许饱和 LF reset；跨行要求 `delta_bytes>=delta_line+end_character`（LF
  单字节、CR 普通、前/中行长度未知不设虚构上界）。只拒绝可证局部不可能，
  不证明隐藏 blob；真实字节/UTF-16 仍由 raw blob oracle 精确判定（如
  `😀\r\n猫éa` 合法坐标与 wide offset12 col6→5 局部可实现但 raw 拒绝）。每 hit 是 1 个
  item，`hits=[]` 文件级命中也是 1 个 item；每页 item 总数 ≤ 实际 limit
  ≤500（schema maxItems/hits.maxItems 与 helper 共同约束），不返回跨页总数。
  `candidate_files` 是实际候选计数（strict u64，full-scan 可 >10000）；
  `scanned_files` 是每页实际检查数（含 lookahead/scan-cap 探测），生产固定
  每页硬上限 `MAX_AST_SCAN_FILES=10000`，所以 schema/helper 强制 strict
  `0..=10000`、`scanned_files<=candidate_files`、file rows ≤ scanned_files；
  `partial_reason` 含 `ast_scan_file_limit_reached`（scan-only 或 combined）
  时必须 `scanned_files==10000` 且 `partial=true`/真实续页 cursor；budget-only
  degraded terminal 可 `partial=false`；`scanned_files==10000` 但无剩余工作的
  完整页合法且**不因等于 10000 自动 truncated**。
- **状态/截断耦合**：`partial` 当且仅当 `next_cursor` 非 null；`next_cursor`
  为服务端编码的非空偶数小写 hex 或不透明 null（decoder 上限 256 KiB
  encoded，**不虚构 encoder 上限**）。`exhausted=planner budget_hit` 且蕴含
  `full_scan=true,truncated=true,complete=false`；`truncated =
  budget_hit || MAX_AST_SCAN_FILES(10000) cap`；`complete = !truncated &&
  !partial`；`partial_reason` 为 null 当且仅当 truncated=false，否则精确
  `candidate_planner_budget_exhausted`（budget-only，exhausted=true；允许
  degraded terminal 无 cursor）/
  `ast_scan_file_limit_reached`（scan-only，exhausted=false，必须
  scanned_files=10000 + partial=true/cursor）/
  `candidate_planner_budget_exhausted;ast_scan_file_limit_reached`（both，
  exhausted=true，同样必须 scanned_files=10000 + partial=true/cursor）。
  允许空页有续（scan cap 未匹配即截断）；预算降级但无 scan cap 的最后页可无续/
  incomplete；恰好 10000 个无剩余文件的 non-truncated complete 页也合法；
  deadline 耗尽始终 typed 504 而非成功 partial，不宣称 HTTP/1 disconnect
  cancel。
- **游标不透明绑定与 fallback**：cursor 内部为 `v=1`、`snapshot_id`、
  `query_digest`（canonical parsed AST JSON 的 blake3，非 raw query）、
  `plan_mode`（exact_candidates/full_scan/full_scan_degraded）、`last_item`、
  `resume`（At/After keyset）及可选 `file_context`；`limit` 不绑定（续页可
  改页大小），等价空白 `q` 共享归一化 digest。结构损坏/未知字段为 400
  `invalid_cursor`、版本不符 400 `unsupported_cursor_version`、错 pin 409
  `snapshot_mismatch`、错 query 409 `cursor_query_mismatch`、错 plan mode
  409 `cursor_plan_mismatch`。`file_context` 仅是文件内续页的 ≤64 KiB
  contributing text/position 优化提示（含 legacy `contributor_offsets` 仅
  兼容读取）；空/超 64 KiB/长度或身份不一致时解码侧忽略并回退整文件求值
  （200 不返回 400），编码侧不发出不可用 context；本地 schema/helper 不以
  不透明 token 证明历史内容完整或 cursor 内部绑定真实性。
- **独立 helper/oracle 与测试**：`tools/test_api_v1_schema.py` 新增
  `SEARCH_AST_*` 常量、`search_ast_effective_limit`、
  `check_search_ast_data_semantics` 与独立 raw blob UTF-8/UTF-16 oracle
  `search_ast_oracle`；schema/helper 强制闭集/严格类型（拒绝 bool/float/
  lone surrogate）、safe snapshot、path UTF-8 byte 严格升序唯一、hit 区间
  排序/去重/半开/UTF-16 次序、同一 file row 每个 byte endpoint 的 UTF-16
  坐标跨所有 start/end 一致 + anchor/相邻局部可实现性（3 个旧 endpoint
  conflict 无 raw 负控 + 2 个一致改 col 的局部不可实现无 raw 负控 + wide
  offset12 col5 局部可实现/raw-only 拒绝对照 + 真实 `😀\r\n猫éa` Unicode
  正控；真实 wide 重叠正控）、raw_files 精确字节/行/UTF-16 对拍、每页 item budget（默认/请求 limit
  ≤500）、flags/reason/work-count 耦合（`scanned_files<=10000`；scan-only/
  combined reason ⇒ `scanned_files==10000` 且 partial/cursor；budget-only
  terminal 合法；10000 无剩余 complete 合法不强制 truncated）、可选
  expected_* oracle 上下文；说明本地不能仅凭 payload 证明 Git/索引来源、
  scan/lookahead 计数真值或不透明 cursor 历史。新增
  `SearchAstContractHttpSchemaTest`（3 项）：(1) OpenAPI 33 paths/参数/错误码/
  info/schema refs、schema 负控与 helper 合法/flag/type/order/byte/UTF-16/
  item-budget mutations、oracle-only omission/replacement、error envelope
  含 `cursor_query_mismatch`/`cursor_plan_mismatch`；(2) 合成 raw UTF-8/UTF-16
  正反控（emoji/CRLF/no-EOL、同起点异结束、重叠、hits=[]、item budget 501、
  limit 上下文）；(3) 真实 clean Git A/B 固定快照（显式 `--snapshot A`，
  CURRENT 保持 B，live HEAD D + dirty/untracked 不改 A）用独立 raw
  `ls-tree -z`/`cat-file` blob oracle 与真实 TCP 全页对拍：limit=1/小页/500、
  续页改 limit、等价空白 q、跨路径/文件内续页、不可用 `file_context`（空
  contributing_values）与旧 offsets fallback（>64 KiB 超大 context fallback
  由既有 Rust lib 单测覆盖，CLI HTTP 请求行先于 decoder 受限）、path-only/纯 NOT/OR filter-satisfied 文件级 hits=[]、
  `alpha AND beta` 跨页全文真值、中文/emoji/CRLF/no-EOL/多行、
  `aa OR aaa` 同起点异结束/重叠、`wide.c`（`😀\r\naaaaaa`）limit
  `[1,1,1,2]` 真实 5 项续页正控（同起点/同终点端点一致）、`unicode_wide.c`
  （`😀\r\n猫éa`）limit `[1,2,2]` 真实 5 项非 byte=char 坐标正控、`bulk` 单文件
  >500 hits、空文件、相邻
  `+`/`%2B` 与 malformed `%`/UTF-8 lossy 字面查询、exact 与 normal
  full_scan、typed 400/409/cursor mismatch/优先级/HEAD fallback/其它方法 405、
  旧 `/api/v1/search` 与 capabilities 回归、CURRENT/HEAD/dirty 固定与
  Git/index 只读指纹。`full_scan_degraded`/scan cap 10000/deadline 504 的受控
  router 注入继续由既有 Rust `lib.rs` 单测覆盖（CLI serve 无预算/clock/cap
  注入 flag，不在 Python 伪造生产 cap/timeout）；既有 Rust
  `search_ast`/evaluator/planner/期限/`api_v1` 测试保持。复现：
  `XREF_BIN=target/release/xref.exe python tools/test_api_v1_schema.py
  SearchAstContractHttpSchemaTest -v`。所有 fixture 均为本地临时 Git 仓库/
  index，不导入外部/非授权数据、不做漏洞探测；本契约不代表 #42 整体完成。

## 4. `GET /api/v1/file`

请求：`path`、`start_line?`、`end_line?`、`snapshot_id`。单次最多返回
5000 行（`MAX_FILE_LINES`）。

返回：`lines[]`、`start_line`、`end_line`、`total_lines`、`lang`、
`encoding`（当前固定 `utf-8-lossy`）、`snapshot_id`。

`start_line == total_lines` 是合法的空末页（返回 `lines=[]`，`200`）；
只有 `start_line > total_lines` 或 `end_line < start_line` 才是 typed `400`。

## 4.1 `GET /api/v1/file/symbols`

请求：`path`、`limit?`（默认 500，上限 2000）、`include_variables?`（默认
`false`）、`include_fields?`（默认 `false`）、`snapshot_id`。`origin` 是保留
的语义 filter；当前未实现 outline 的 origin 限定，显式传入会返回
`400 bad_request`，不会静默返回未限定结果。其它未知扩展参数按全局约定忽略。

返回该文件已索引符号的 outline：`symbols[]`（`symbol_id`、`name`、`kind`、
0-based UTF-16/byte 范围）、`truncated`。按行/列稳定排序；`truncated=true`
表示超过 limit，不是文件没有更多符号。

outline 面向导航，默认不返回 `kind=variable` 与 `kind=field`：函数体内
临时变量和结构体成员会淹没函数、类型和宏。需要成员的数据型客户端显式传
`include_variables=true` / `include_fields=true`；`truncated` 按过滤后的
结果计算。

**#213 契约 formalize**：OpenAPI 新增第 19 条既有路径 `GET
/api/v1/file/symbols` 与 `docs/api/schemas/file-symbols-response.schema.json`
（`limit` 请求合法范围为当前 64-bit Rust usize/u64 可表示的非负整数
0..=18446744073709551615，超过 u64::MAX 的溢出按既有提取 400，helper 对
query-context 的 `requested_limit` 同样拒绝越界整数；闭集
`snapshot_id,path,symbols,truncated`；symbol 闭集 9 字段
`symbol_id,name,kind,start_byte,end_byte,start_line,start_character,
end_line,end_character`，`symbol_id` 为 SQLite i64，byte/UTF-16 坐标为
u32；`symbols` 具体位置列表无 `uniqueItems`/distinct-id 假设，同一
`symbol_id` 与相同字段对象（不同 location/role/origin 行）可重复；静态
maxItems 2000，`truncated=true` 必非空；不添加 builder-only 的
`end>=start`、排序或 name/kind 非空/枚举约束）。独立 helper
`check_file_symbols_data_semantics` 校验闭集 shape、opaque 字符串/数值范围
（bool 非 int、float 拒绝）、是否需要 query-aware `requested_limit`
（缺省 500/clamp1..2000：0→1；truncated=true 恰为 effective_limit 项、
=false 至多该数，不声称总数）以及可选 request/SQL/blob oracle 精确上下文；
静态 shape 检查不认证索引。实际 SQL 为 `symbols s JOIN symbol_locations l`
按 file_id、独立 `kind!=variable`/`kind!=field`、`ORDER BY l.line,l.col,l.id
LIMIT effective_limit+1`；坐标由固定 pack `String::from_utf8_lossy` 文本经
`Utf16LineIndex` 计算（0-based 行/UTF-16 col，byte 先 clamp 文本长度再退到
UTF-8 char boundary，原始 start_byte/end_byte 保留，SMP 计 2 UTF-16 units）。
真实 loadable metadata 的重复同位置 row、u32 MAX/越界 byte、end<start 与
字符内部 byte 均按既有生产 clamp 行为接受与校验。错误保持既有 typed
envelope：提取期 400 优先、可解析错 pin 409 优先于 origin/path、`origin`
出现（含空）400、缺文件 404、HEAD GET fallback/405、未知参数忽略；无生产
query/SQL/route/retained/CLI/MCP/Web/index 改动。

## 4.2 `GET /api/v1/file/history`

固定提交的单文件最近历史只读 HTTP 入口（#70），桥接库
`xref-index::history::recent_file_history_for_snapshot`；本入口不做 diff、
UI、rename follow、跨项目历史、自动 fetch 或历史索引，也不提供多文件/目录
历史、blame 或分页 cursor。固定快照的有界行范围 blame 是独立的
`GET /api/v1/file/blame`（§4.3，桥接 `docs/git-blame.md` 库接口）。#84 的
分页历史是独立新入口 `GET /api/v1/file/history/pages`（§4.5，桥接 #83
`FileHistorySession`）；本 §4.2 的路径、参数、响应与行为保持不变。

#96 的目录分页历史是独立新入口 `GET /api/v1/directory/history/pages`（§4.7，
桥接 #95 `DirectoryHistorySession`）；本 §4.2 的路径、参数、响应与行为保持不变。

请求：**必填显式** `snapshot_id`、`path`（规范化 repo 相对路径：非空、`/`
分隔、无绝对路径/`..`/`.`/空段/反斜杠/控制字符、长度 <=4096 字节），可选
`limit`（默认 20，上限 100）、`max_commits_scanned`（默认 256，上限 4096）、
`max_output_bytes`（默认 262144，上限 1048576）；`0`/超上限/非法数字返回
`400 bad_request`，不静默 clamp。缺少/空 `snapshot_id` 返回 `400
bad_request`；不匹配 loaded snapshot（含旧 pin）返回 `409
snapshot_mismatch`。未知扩展参数按全局约定忽略，不能覆盖仓库/commit。

固定提交与本地仓来源：

- 历史起点 commit 只来自 pinned snapshot immutable manifest 的
  `source_revision`（`kind=git`、`status=clean`、完整 commit）；绝不读取 live
  HEAD、当前脏工作树或索引内容冒充旧版本。dirty/unknown/legacy/非 Git 快照
  返回 `409 snapshot_revision_unavailable`，不是空 200 历史。
- 本地仓来源是服务端启动时固定的授权路径：`ServerOptions.root` 只来自显式
  `xref serve --root`（或程序化构造传入 root）；未显式传 root 时，**每次
  history 查询回退到已加载 generation immutable manifest 中明确记录的非空
  `root`**。CLI 不在 `serve` 前预读 manifest root，root 与 pinned snapshot
  必然来自同一次加载的 generation，避免 CURRENT A→B 换代 TOCTOU；也绝不从
  cwd/`.` 或任何可写路径推断。两者皆缺时在启动 Git 前直接返回
  `409 history_repository_unavailable`（非 history 功能的启动/服务保持兼容）。
  HTTP 请求没有任何 `repo`/`root`/`commit` 参数可改变它。
  - **信任边界**：manifest 的 `root` 回退值继承索引目录/generation 文件的
    信任边界；能改写索引目录或 manifest 的人可以把 history 仓库根改到别处。
    因此索引目录与授权仓根必须同等保护，manifest 中的 `root` 不是独立签名
    的可信配置。
  - **启动校验**：`xref serve --root` 启动时只固定配置，不强制要求它当时是
    Git 仓库、也不要求与 manifest `root` 一致；不匹配/非 Git/不可验证时在每次
    history 查询按契约 fail closed（如 `409 history_repository_unavailable`/
    `snapshot_revision_unavailable` 等），不是启动失败。仓库必须是
    单个 Git worktree top-level 且非 partial/promisor clone（`git worktree add`
    linked worktree root 的 top-level 是 linked worktree 自身，共享 primary
    common-dir 对象库；#271 已验证兼容既有 history 校验与只读语义）；底层仍只
    调用只读 Git plumbing、设置 `GIT_NO_LAZY_FETCH=1`、要求 Git >=2.45，不
    fetch/checkout/写对象库。

响应（200）：`snapshot_id`、`recorded_commit`、`path`、`limit`、
`max_commits_scanned`、`max_output_bytes`、`entries[]`（与库
`FileHistoryEntry` 一致：`commit`、`parents[]`、`author_name`、
`author_email`、`author_time`、`committer_time`、`subject`）、
`commits_scanned`、`output_bytes`、`complete`、`truncated`、`shallow`、
`renames_followed=false`、`rename_boundary_note`、`incomplete_reasons[]`
（`limit_reached`、`commit_scan_limit_reached`、`output_byte_limit_reached`、
`shallow_repository`）。条目按 commit 从新到旧返回 literal 路径历史；merge
commit 若相对任一 parent 改变该路径则计入；不跟随 rename。

部分结果（200 partial）：达到 `limit`/`max_commits_scanned`/
`max_output_bytes` 或 shallow 时仍返回 `200` 且显式带
`complete=false`、`incomplete_reasons`；`truncated` 只反映 cap 类原因
（limit/scan/output），`complete` 仅当 `incomplete_reasons` 为空。因此
shallow 可以是 `truncated=false && complete=false`。partial 不是错误，也不能
当作完整历史。

错误映射：

- `400 bad_request`：缺/空/纯空白 `snapshot_id`、malformed query、非法
  `path`/`limit`/`max_commits_scanned`/`max_output_bytes`
  （`HistoryError::Invalid*`）。
- `404 not_found`：路径在 recorded commit 不是 tracked blob
  （`PathUnavailable`）。
- `409 snapshot_mismatch`：非空 `snapshot_id` 按原始字面不等于 loaded
  snapshot（含旧 pin 及前后空格/tab 包裹的 pin，**不 trim**；该检查先于
  root/Git 访问，存在或缺失路径都返回 409）。
- `409 snapshot_revision_unavailable`：dirty/unknown/legacy/非 Git 快照，
  或 manifest 中 recorded commit 格式非法
  （`SnapshotRevisionUnavailable`/`InvalidCommitId`）。
- `409 history_repository_unavailable`：固定授权 root 不是单一 Git worktree
  top-level（`NotGitRepository`）或未配置。
- `409 history_repository_unsupported`：partial/promisor clone
  （`UnsupportedRepository`）。
- `409 history_object_missing`：recorded/祖先 commit 或 tree/object 缺失或
  不可读（`CommitUnavailable`/`MissingObject`）。
- `500 history_git_unsupported`：Git <2.45 或版本无法解析
  （`UnsupportedGitVersion`）；`500 internal`：malformed commit 或 Git 命令
  执行失败。

测试：`crates/xref-server/tests/file_history.rs` 5 项真实临时 Git fixture +
HTTP router 用例：pin B 只见 A、pin C 见 C/A、pin D 见 D/C/A，逐字段与独立
`git log/show/cat-file` oracle 对拍；limit/scan/output cap 200 partial；旧/
错 pin 409；shallow 200 partial；dirty/legacy/非 Git 快照 409；缺祖先/tree
对象 409 `history_object_missing`；partial marker 409；非 Git 授权 root；请求
附带 `repo`/`root`/`commit` 未知参数不改变固定来源；并核对 capabilities。
测试并覆盖前后空格/tab 包裹正确 pin 在存在/缺失路径上均为 409 且先于
Git（含无授权 root 的 router）：见 `file_history.rs` 同一用例。
复现：`cargo test -p xref-server --test file_history -- --nocapture`。

MCP 只读薄适配 #167 `openxref_file_history` 只调用本 §4.2 的
`GET /api/v1/file/history`；HTTP 路由、query schema、固定预算与响应字段不变。
服务端仅做一处精确 pin 身份修复：`v1_file_history_in` 只用
`trim().is_empty()` 判缺/空白必填错误，非空原始 `snapshot_id` 不 trim、原样
传给 `check_snapshot`，并保证在 authorized root/Git 访问之前完成 pin 比对
（前后空格/tab 包裹的 loaded pin、A/B 错 pin、存在和缺失路径均先返回 409
`snapshot_mismatch`；空白 pin 仍 400）。检查服务端 `V1FileHistory` query
提取器可见其 `Deserialize` 仅消费 `snapshot_id`/`path`/`limit`/
`max_commits_scanned`/`max_output_bytes` 并默认 `limit=20`、
`max_commits_scanned=256`、`max_output_bytes=262144`（未知扩展参数遵循本节/
全局忽略约定）；MCP 适配器在本地更严格拒绝所有未知字段与空白 pin，只发送
`snapshot_id`（一次编码保持原字面，不 trim）、`path` 与可选 `limit`，绝不
发送预算覆盖参数。详见 §12。

**机器可验证固定快照契约（#220）**：上述既有 `GET /api/v1/file/history`
200 响应（#70/#167 单文件近期历史，不是 #180 分页历史）由闭集 Draft 2020-12
`docs/api/schemas/file-history-response.schema.json` 及 OpenAPI
`GET /api/v1/file/history` path 定义（path set 21→22，仅文档化既有路由，
不新增/修改生产 Rust、CLI、MCP、Web、其他路由、索引格式、授权 root 或 Git
访问策略）。顶层闭集 15 字段为 `snapshot_id`、`recorded_commit`、`path`、
`limit`、`max_commits_scanned`、`max_output_bytes`、`entries`、
`commits_scanned`、`output_bytes`、`complete`、`truncated`、`shallow`、
`renames_followed`、`rename_boundary_note`、`incomplete_reasons`；entry 闭集
7 字段为 `commit`、`parents`、`author_name`、`author_email`、`author_time`、
`committer_time`、`subject`。`recorded_commit`、`entry.commit` 与
`entry.parents[]` 均为完整小写 40/64 位 hex Git OID（严格全串匹配，不接受尾
LF/大写/半截长度；真实 SHA-1 与 SHA-256 仓库均合法）；`parents` 来自真实原始
commit 对象的全部 parent header（root 为空、merge 可为多个，不强制
first-parent/单 parent），merge 相对任一父改变该 literal path 即计入。
`author_time`/`committer_time` 为有符号 i64 Unix seconds，负数/0/边界合法，
不假定非负或单调；`author_name`/`author_email`/`subject` 保留 production
lossy/opaque 文本语义（可为空或含非 ASCII、emoji、引号、控制字符，不施加
不成立的非空/日期/路径限制）。`path` 原样回显规范化 literal repo 相对请求路径；
`renames_followed=false` 且 `rename_boundary_note` 为固定 production
`RENAME_BOUNDARY_NOTE`。

请求 query 保持既有 `ApiQuery<V1FileHistory>` 行为：显式必填 `path`/
`snapshot_id`；`snapshot_id` 仅用 Rust `trim().is_empty()` 判断缺/空/纯空白
（400 `bad_request`），非空 raw pin 与 loaded snapshot 按字节原样比较且**不
trim**（所以前后空格/tab/NBSP/U+3000 包裹的正确 pin 仍为 409
`snapshot_mismatch`，且该检查先于 authorized root/manifest/Git/path/limit
校验）。未知扩展参数按既有全局约定忽略（本路由不引入 #217 strict whitelist），
`repo`/`root`/`revision`/`commit` 等参数不能选择或覆盖固定授权仓库、manifest
recorded commit 或路径。`limit` 1..=100 默认 20、`max_commits_scanned`
1..=4096 默认 256、`max_output_bytes` 1..=1048576 默认 262144，越界/非法
返回 400 且不 clamp；数值经实际 Rust `usize::from_str` 提取（前导 0 与
percent-encoded `+` 可接受；原始 `+` 经 form 解码为空格被拒绝；>u64MAX 提取
溢出 400）。缺少必填 `path`、重复已知参数、非法/溢出数值等提取错误为 400。
仓库来源保持显式 `--root`/`ServerOptions.root` 优先，否则每次回退 loaded
immutable manifest 中记录的 root；两者皆缺或非单一 Git worktree root 返回
409 `history_repository_unavailable`；dirty/unknown/legacy/非 Git provenance
或非法 recorded commit 返回 409 `snapshot_revision_unavailable`；
partial/promisor repository 返回 409 `history_repository_unsupported`；
缺 recorded/祖先 commit 或 tree/object 返回 409 `history_object_missing`；
Git <2.45/无法解析版本为 500 `history_git_unsupported`；malformed commit/
固定 Git 命令失败为 500 `internal`；有效路径在 recorded commit 非 tracked
blob 为 404 `not_found`。路由仅注册 GET 且无显式 HEAD 405：axum 默认 HEAD
fallback 运行同一校验/handler 并返回与 GET 相同 status/`Content-Type`/
`Content-Length`、空 body（200 与错误响应皆然）；其他方法返回 405。

无 Git oracle 也可证明的局部 semantic 不变量由 schema 与独立
`check_file_history_data_semantics` 强制：`len(entries) <= min(limit,
commits_scanned)`；`1 <= commits_scanned <= max_commits_scanned`；
`0 <= output_bytes <= max_output_bytes`，且 `output_bytes` 精确等于各返回
entry 按 Rust `serde_json::to_vec(&FileHistoryEntry)` 声明字段顺序/escaping/
整数语义生成的紧凑 UTF-8 JSON 字节长度之和（不是 HTTP body/raw Git 字节；
空 `entries` 为 0）；`complete` iff `incomplete_reasons` 为空；`truncated`
iff reasons 含 `limit_reached`/`commit_scan_limit_reached`/
`output_byte_limit_reached`；`shallow` iff reasons 含 `shallow_repository`；
reasons 为固定 production push 顺序 `[limit_reached,
commit_scan_limit_reached, output_byte_limit_reached, shallow_repository]` 的
唯一子集；`limit_reached` 与 `commit_scan_limit_reached` 互斥；
`limit_reached` 要求 `commits_scanned >= limit+1` 且无 output cap 时
`len(entries) == limit`；`commit_scan_limit_reached` 要求
`commits_scanned == max_commits_scanned`；`output_byte_limit_reached` 要求
`len(entries) < min(limit, commits_scanned)`（严格小于：production 仅在遍历
selected 时下一条完整 entry 无法取得/容纳才置 output reason，满页 selected
不能再仅追加该 reason）；页内 `entries[].commit` OID 身份必须唯一（单次有界
全祖先遍历每个 commit identity 至多一次、selected 是子序列；不强制 parent
列表去重或时间排序；重复 commit OID 即使协调重算 exact `output_bytes` 也被
本地拒绝，但替换为另一个本地合法未使用 OID 仍需 oracle）；output cap 因完整
entry 不可拆或 oversized raw commit 可停在空 `entries`/`output_bytes=0`，
不必须填满字节预算；shallow-only 不必返回 `limit` 条。局部 schema/helper
检查**不**认证真实
ancestry、attribution/提交顺序、exact pin/root 或修改证据：这些由
`tools/test_api_v1_schema.py` 的 `FileHistoryContractHttpSchemaTest` 用独立
raw Git oracle（`git rev-list --max-count` 全祖先 + raw `cat-file commit` +
逐 parent tree/path 比较）及真实 HTTP fixture 验证，覆盖固定 A/B/C/D 提交、
merge 相对任一父改变、同路径 create/delete/recreate/rename 边界、非单调
与 i64 边界时间/控制字符/emoji/lossy metadata、SHA-256 仓库、scan crossing/
cap、limit K+1、output 刚好容纳/少 1、组合/shallow、dirty/unknown/legacy/
partial/缺对象等负控及 schema/helper/oracle-only payload mutation；新增真实
payload mutation 负控：limit-only 满页仅追加 `output_byte_limit_reached`、
完整两 entry/scanned=2 结果重分类 output-only cap、重复 entry.commit OID
（精确复制及不同 metadata 但协调重算 `output_bytes`）均被 helper 拒绝，
同时保留真实 cap S/S−1、合法 shallow-only、output-only 已选一条但下一条未
返回等正控。

## 4.3 `GET /api/v1/file/blame`

固定快照单文件有界 1-based 闭区间只读 Git blame HTTP 入口（#78），是
`docs/git-blame.md` 中 `pinned_file_blame_for_snapshot` 的薄 adapter，不重写
Git blame 库，不做 Web、MCP、diff、分页或大仓结论。

请求：**必填** `snapshot_id`、`path`、`start_line`、`end_line`。
`start_line`/`end_line` 是 **1-based closed** 区间；`path` 是规范化
repo-relative 路径（与 history 相同：非空、`/` 分隔、无绝对路径/`..`/`.`/
空段/反斜杠/控制字符、长度 <=4096 字节）。缺少/空 `snapshot_id` 返回 `400
bad_request`；缺少其它必填字段或 malformed/重复已知参数同样 `400
bad_request`。不匹配 loaded snapshot（含旧/错 pin）返回 `409
snapshot_mismatch`，绝不切换 CURRENT/HEAD 或回落到当前代。

服务端固定预算：`max_lines=200`、`max_output_bytes=262144`（256 KiB）、
`timeout_ms=5000`，与 `xref-index::history::FileBlameOptions::default()`
（#77 默认）一致，**v1 请求不接受任何预算扩大或覆盖参数**。本路由对
query 白名单严格：只接受 `snapshot_id`/`path`/`start_line`/`end_line`；
任何 `max_lines`/`max_output_bytes`/`timeout_ms`/`timeout` 等预算参数或
`repo`/`root`/`commit` 等未知参数（含 percent-encoded 名称）都返回 `400
bad_request`，不会静默忽略（这是对 §1 全局“未知额外参数忽略”的显式例外，
使固定预算与固定来源 fail-closed）。参数名和 value 都严格校验：`%` 后必须
随之两位合法 hex 且解码字节必须是有效 UTF-8，否则（包括 `path` 的非法百分号
转义/无效 UTF-8 以及 `snapshot_id`/`start_line`/`end_line` 的畸形值）在进入
Git 前返回 `400 bad_request`；校验只做合法性判定，不做二次解码或写回字段，
保留标准表单一次解码与 `+`→空格语义（`path=src/liter%25ZZ.c` 命中 literal
`src/liter%ZZ.c`，而 `path=src/liter%ZZ.c` 为 400；`path=src/t%EF%BF%BD.c`
命中 U+FFFD 文件，而 `path=src/t%FF.c` 为 400）。`timeout_ms=5000` 是库 Git
子进程选项，
不是整条 HTTP 请求的 SLO（admission 排队、连接/调度等不在其中），其它路由
不变。

固定提交与本地仓来源：

- blame 只使用当前已加载 reader 的不可变 manifest `source_revision`
  （`kind=git`、`status=clean`、完整 commit）作为 recorded commit；不使用 live
  HEAD、工作树文件或请求传入的任意 revision，也不从 CURRENT 换代。
  dirty/unknown/legacy/非 Git 快照返回 `409 snapshot_revision_unavailable`，
  不是空 `200 complete`。
- 仓库根与 history 完全一致：显式 `ServerOptions.root`（`xref serve --root`
  或程序化构造）优先；未显式传 root 时每次查询回退到已加载 immutable
  manifest 的记录 `root`，绝不从 cwd/可写路径推断；两者皆缺返回 `409
  history_repository_unavailable`。请求没有任何自定义 root/revision 参数。
- 底层复用 #77 只读保护：Git >=2.45 + `GIT_NO_LAZY_FETCH=1`、有效
  partial/promisor 配置拒绝、有效 `blame.*` 配置（`blame.ignoreRevsFile` 等）
  typed `UnsupportedConfiguration` 拒绝、只读 `blame --line-porcelain -L ...
  <commit> -- <path>`（无 `-M`/`-C`）、bounded 子进程时间/stdout 读取；
  不 fetch/checkout、不写工作树/对象库、不从工作树取源码。

响应（200）：`snapshot_id`、`recorded_commit`、`path`、`start_line`、
`end_line`、`max_lines`、`max_output_bytes`、`timeout_ms`、
`lines[]`（按快照行号升序；每项仅 `line_number`（1-based snapshot）、
`commit`（porcelain 来源 commit OID）、`source_path`（porcelain filename
原样解转义，不归一化成请求路径）、`original_line`（1-based 来源原行号））、
`output_bytes`、`complete`、`truncated`、`shallow`、
`moves_copies_followed=false`、`attribution_note`、`incomplete_reasons[]`
（`output_byte_limit_reached`、`timeout_reached`、`shallow_repository`）。
不返回源码文本、作者、提交消息，不制造 `cursor`/`next_cursor`/`next_offset`
或分页。

部分结果（200 partial）：库子进程输出字节或时间预算触发时返回 `200` 且
`complete=false`、`truncated=true`、对应 `incomplete_reasons`，只包含截断前
以 LF 终止且行号连续的完整 porcelain 记录；shallow 仓库返回 `200` 且
`shallow=true`、`complete=false`、`truncated=false`、
`incomplete_reasons=["shallow_repository"]`（完整区分与 history 一致：
`complete = incomplete_reasons.is_empty()`）。任何截断/不完整结果绝不标
`complete=true`，也绝不返回空 lines + complete 来伪装成功。区间/EOF/配置等
失败均返回 typed 错误而非 partial。

错误映射：

- `400 bad_request`：缺/空 `snapshot_id`、缺必填参数/malformed/重复参数、
  未知/预算 query 参数、非法 `path`（`InvalidPath`）、非法或越界区间
  （`InvalidLineRange`、`LineRangeTooLarge`、`LineOutOfRange`；含 0 行号、
  `start_line > end_line`、区间超过 `max_lines=200`、越过 EOF）。
- `404 not_found`：路径在 recorded commit 不是 tracked blob
  （`History(PathUnavailable)`）。
- `409 snapshot_mismatch`：`snapshot_id` 不是 loaded snapshot（含旧 pin）。
- `409 snapshot_revision_unavailable`：dirty/unknown/legacy/非 Git 快照或
  manifest recorded commit 格式非法（`SnapshotRevisionUnavailable` /
  `InvalidCommitId`）。
- `409 history_repository_unavailable`：授权 root 不是单一 Git worktree
  top-level（`NotGitRepository`）或未配置。
- `409 history_repository_unsupported`：partial/promisor clone
  （`UnsupportedRepository`）或存在有效 `blame.*` 配置
  （`UnsupportedConfiguration`）。
- `409 history_object_missing`：recorded commit/祖先/tree/object 缺失或不可读
  （`CommitUnavailable` / `MissingObject`）。
- `500 history_git_unsupported`：Git <2.45 或无法解析版本
  （`UnsupportedGitVersion`）；`500 internal`：`MalformedOutput`、`GitCommand`
  或固定服务端选项校验失败（`InvalidMaxLines`/`InvalidOutputByteCap`/
  `InvalidTimeoutMs`，正常不可达）。

测试：`crates/xref-server/tests/file_blame.rs` 4 项真实临时 Git fixture +
HTTP router 用例：真实路径 `src/中文 空格 file.c` 的 A/B 两个独立 pin 的
单行（2..2/3..3）与多行（1..4/1..5）响应与同 pin
`pinned_file_blame_for_snapshot` 结果逐字段（含 lines 四项、output_bytes、
complete/truncated/shallow/incomplete_reasons/moves_copies_followed）对拍；
未 pin C 提交 + live 脏工作树/untracked 不影响 A/B 且 `.git`/工作树逐字节
不变；错 pin 409；缺参数/坏区间/0/start>end/超 200/起点与终点越 EOF/缺路径/
坏路径/未知与预算参数（含 percent-encoded、repo/root/commit）400；dirty/
legacy/非 Git 快照 409 `snapshot_revision_unavailable`，非 Git root 与无
root 409 `history_repository_unavailable`，partial marker 与有效
`blame.ignoreRevsFile` 409 `history_repository_unsupported` 且不 fetch/不改仓库，
缺 tree 对象 409 `history_object_missing`；shallow 200 partial
（`shallow_repository`）与固定 256 KiB output cap 200 partial
（`output_byte_limit_reached`、`complete=false`、`truncated=true`、只返回
完整前缀、无游标）；并核对 capabilities 新 endpoint/limits/feature。
复现：`cargo test -p xref-server --test file_blame -- --nocapture`；
`crates/xref-server/tests/file_blame_query_encoding.rs` 1 项真实文件编码控制：
`path=src/liter%25ZZ.c`→200 literal `src/liter%ZZ.c`、`path=src/liter%ZZ.c`→
400；`path=src/t%EF%BF%BD.c`→200 U+FFFD 文件、`path=src/t%FF.c`→400；
`%2525` 一次解码不二次解码；中文+空格+加号合法编码正控；所有 400 无 `lines`、
不进入 Git/仓库不变。复现：
`cargo test -p xref-server --test file_blame_query_encoding -- --nocapture`。

**#217 契约 formalize**：仅正式化既有 `GET /api/v1/file/blame`：OpenAPI 新增
第 21 条既有路径（operationId `getFileBlame`，GET-only + axum 默认
HEAD GET-fallback；其他方法 405）与
`docs/api/schemas/file-blame-response.schema.json`，并新增独立 helper/
真实 HTTP/Git oracle 测试与文档；生产 `V1FileBlame`、
`validate_blame_query_parameters`、`v1_file_blame_in`、
`authorized_history_root`、`pinned_file_blame_for_snapshot` 及错误映射/
默认 serve/CLI/MCP/Web/索引行为均未改（若发现生产缺陷另票真实复现）。

- **请求/优先级**：严格四参数白名单 `snapshot_id`/`path`/`start_line`/
  `end_line`，仅一次 form decode（`+`→空格、`%25` 字面 `%` 不二次解码），
  key/value 严格 percent/UTF-8 校验不写回；unknown（含编码名、预算
  `max_lines`/`max_output_bytes`/`timeout_ms`/`timeout`、`repo`/`root`/
  `commit`）、duplicate known、缺失必填、畸形 value/key、usize overflow
  提取期 400 先于 pin/root/Git。`snapshot_id` 解码后按 Rust `str::trim`
  Unicode White_Space strip 后非空：缺失/空/纯 White_Space 400；非空
  trimmed 值按字节精确比对 loaded snapshot，前后 Rust-trim 空白（ASCII/
  NBSP/U+3000 等）包裹的正确 pin 可匹配，非 White_Space U+FEFF 或双编码
  字面 `%20` 不 trim 并 409 `snapshot_mismatch`；错 pin 409 先于 root/
  source/path/range，且无 CURRENT/HEAD/worktree fallback。`path` 严格
  normalized repo-relative（非空、<=4096 UTF8 bytes、正斜杠、无 leading
  slash/反斜杠/NUL/control/空段/`.`/`..`），非法 400，合法但 recorded
  commit 不存在/非 tracked blob 404；`start_line`/`end_line` 1-based
  inclusive 正整数（当前 64-bit Rust usize；>u64MAX 提取 400），要求
  end>=start、span<=200 与实际 EOF，0/反向/>200/越 EOF 400 不 clamp。
- **来源授权与固定预算**：`recorded_commit` 来自 loaded immutable
  manifest `source_revision` clean single-repo Git commit，忽略 live HEAD/
  工作树/请求 revision；dirty/unknown/legacy/non-Git/invalid commit ->
  `409 snapshot_revision_unavailable`（先于 path/range/Git）；显式
  `--root` 优先，否则 manifest root，两者缺或非单一 Git worktree top-level
  -> `409 history_repository_unavailable`；partial/promisor 或有效
  `blame.*` 配置 -> `409 history_repository_unsupported`；缺 commit/
  ancestor/tree/object -> `409 history_object_missing`；Git<2.45 ->
  `500 history_git_unsupported`；malformed porcelain/Git 命令/固定 option
  失败 -> sanitized `500 internal`。预算固定 `max_lines=200`、
  `max_output_bytes=262144`、`timeout_ms=5000`（库 Git 子进程选项，非 HTTP
  SLO），不可覆盖；只读保护 `GIT_NO_LAZY_FETCH=1`，不 fetch/checkout/写仓。
- **闭集响应与本地可证不变量**：`file-blame-response.schema.json` 闭集
  16 字段 `{snapshot_id,recorded_commit,path,start_line,end_line,max_lines,
  max_output_bytes,timeout_ms,lines,output_bytes,complete,truncated,shallow,
  moves_copies_followed,attribution_note,incomplete_reasons}`；`lines` 每项
  闭集 4 字段 `{line_number,commit,source_path,original_line}`，
  `recorded_commit`/`line.commit` 严格小写完整 40 或 64 hex OID（无尾 LF
  宽松 regex，支持真实 SHA-256 64-hex），`path` 回显 validated request
  path，`source_path` 为 porcelain filename 解转义原词（可不同于 request
  path，例如 rename 前源路径），opaque 无 builder-only regex/CR-LF/长度
  限制；`moves_copies_followed=false`、`attribution_note` 固定
  `BLAME_SEMANTICS_NOTE`、预算固定 const。独立 helper
  `check_file_blame_data_semantics` 无 oracle 证明：path normalized、range
  span<=200、lines line_number 从 start_line 连续且不越 end_line、
  original_line 正数（独立于且不派生自 snapshot line_number，数值可相同）、
  `len(lines)<=requested_lines`；所有 non-truncated 结果（`truncated=false`，
  含 complete=true 与 shallow-only complete=false）必须恰覆盖完整请求区间
  且非空；仅 truncated 结果（output cap 或 timeout）可为 0..requested 连续
  完整记录前缀（空前缀合法）；`output_bytes<=max_output_bytes` 且不小于每条
  返回完整 LF 终止 porcelain 记录的保守下界
  `sum(len(commit)+len(str(original_line))+len(str(line_number))+15)`
  （header 空格/LF 3、filename 前缀/LF 10、TAB/content-LF 2；timeout
  空前缀/0 bytes 仍合法）；无 timeout 的 `output_byte_limit_reached` 必须
  `output_bytes==262144`（有界 reader 填满 cap 后才标记超量），而
  timeout 与 output cap 并存时保留 `stdout_stalled` 清空 buffer 的真实边界：
  `output_bytes` 只能恰为 262144（保留 cap）或 0（清空 buffer/空前缀，
  结合记录下界则 records 为空），不可能为任何中间字节数（helper 与 schema
  if/else 同步）；且 `output_bytes==262144` 本身不推出
  output-limit（恰好 EOF 于 cap 合法）；`incomplete_reasons` 为
  `[output_byte_limit_reached,timeout_reached,shallow_repository]` 固定
  生产顺序的无重复子集、`complete iff reasons empty`、
  `truncated iff reasons contains output/timeout`、`shallow iff reasons
  contains shallow_repository`；因此 shallow-only 是 complete=false/
  truncated=false/shallow=true，不强行等于 truncated，但仍必须完整区间。
  `requested_snapshot_id` 上下文按 Rust Unicode White_Space trim 绑定 pin；
  expected recorded/path/range/lines/output_bytes/flags/reasons 绑定 oracle
  预期。
- **本地检查 vs Git oracle**：schema/local checker 不能认证证据：实际
  `lines` 的 OID/source_path/original_line/line_number、`recorded_commit`
  来源、精确 `output_bytes` 原始 porcelain stdout 字节（或 262144 截断
  前缀）、真实 shallow 检测与 output-cap/timeout 触发/前缀均必须由独立
  raw `git blame --line-porcelain -L start,end commit -- path` oracle 校验；
  本地检查拒绝不可能 payload（有记录却 0/1 bytes、无 timeout 的非 cap
  output-limit、output cap+timeout 的 1/262143 等中间字节、过短/全空
  shallow-only），但在本地边界内仍合法的替换
  （例如 complete 非 cap 的 `output_bytes+1`、恰好 cap 的 EOF 字节数、
  合法 OID/source_path）不传 expected/oracle 仍会通过本地检查，需 oracle
  识别，不宣称所有 byte 替换都可局部证明。真实 HTTP timeout 无法通过固定
  5000ms v1 预算确定性复现，本票明确仅以 schema/本地语义覆盖
  `timeout_reached` 合法组合，不冒充实测。
- **测试**：`FileBlameContractHttpSchemaTest` 新增真实 Git A/B 固定提交
  （CURRENT B、live commit C 与 dirty/untracked 不污染 A/B，CURRENT tombstone
  仍固定）、独立 raw `git blame --line-porcelain` 逐字节 parser/oracle；
  覆盖 A/B 多提交单行/多行/200 行、rename 后 `source_path` 原始旧路径、
  中文/空格/+/literal `%2B` 路径与邻近错解码/双编码负控、Rust trim padded
  pin（ASCII/NBSP/EM SPACE/EN SPACE 等）与非 White_Space FEFF/零宽/双编码
  409、blank 400、提取 400 先于 pin、错 pin 409 先于 bad path/range、非法
  path/range/EOF/4097 400、缺路径 404、GET/HEAD fallback与 405、CURRENT/
  index/repo 指纹不变；真实 dirty/legacy/非 Git snapshot、非 Git root、
  缺 root/source（无 `--root` server）、partialClone、`blame.*` 配置、
  缺 tree object typed 错误；真实 shallow 200 shallow-only incomplete、
  固定 256KiB output cap 实跑 partial（complete=false/truncated=true/
  reasons output/连续前缀/无 cursor）及真实 SHA-256 仓库 64-hex OID 通过；
  real payload schema/helper 负控（字段/类型/范围/OID 尾 LF/大写/path 规则/
  flags-reasons 双向矛盾/重复/顺序/complete 覆盖/helper-only float/path）、
  6 组真实 mutation（完整 3 条记录 output_bytes=0/1、真实 cap partial
  output_bytes=262143/0、真实 shallow-only 去掉末条/全空 lines 均拒绝）、
  output cap+timeout（两原因与三原因）中间字节 1/262143 负控、
  timeout 空前缀/0 bytes、timeout+output cap stalled 清空 0/空前缀与
  cap 前缀、cap-sized EOF 合法正控，oracle-only 证据替换
  （OID/source_path/output_bytes/recorded_commit 本地合法但 oracle 拒绝，
  如 complete 非 cap output_bytes+1）、opaque source_path/64-hex/path 4096/
  超时合法组合正控；OpenAPI 第 21 路径/参数/响应枚举/schema/描述测试。
  复现：
  `python tools/test_api_v1_schema.py FileBlameContractHttpSchemaTest`。

## 4.4 `GET /api/v1/file/diff`

固定快照对的同仓单文件只读文本 diff HTTP 入口（#81），是
`docs/git-diff.md` 中 `pinned_file_diff_for_snapshots` 的薄 adapter，不重写
Git diff 库（`xref-index::history` 负责固定 flags/配置隔离/只读保护/预算/解析）。
不做 Web、history 分页、任意历史 revision、客户端选代、热切换、跨仓或
全仓 diff；#170 仅新增只读 MCP 薄适配 `openxref_file_diff`（见 §12），不新增
diff 语义、pair 发现/选代或额外 Git 路径。#223 仅 formalize 既有路径：
OpenAPI path-set 22 -> 23 加入 `GET /api/v1/file/diff`、新增闭集
`docs/api/schemas/file-diff-response.schema.json`、独立 semantic checker 与
真实 HTTP/raw Git oracle 测试，无生产 Rust/CLI/MCP/Web/索引/配置或响应
形状变更。

**启动配置与固定 pair 生命周期（仅运维可控）**：

```bash
# old = 显式指定的保留代（只读加载，持有 reader lease）；new = 本次 serving snapshot（CURRENT）
xref serve -i .xref -r /path/to/local/git/repo --file-diff-old-snapshot gen-OLD --port 7890

# 也可用 --snapshot 指定 serving snapshot（此时 new = gen-NEW），old 仍是保留代
xref serve -i .xref -r /path/to/local/git/repo --snapshot gen-NEW \
  --file-diff-old-snapshot gen-OLD --port 7890
```

- 方向固定：`old` = `--file-diff-old-snapshot <generation>` 指定的保留代，
  `new` = 本次 serve 的 serving snapshot（默认 `CURRENT`，或显式 `--snapshot`
  指定的 retained generation）。启用固定 diff pair 时，**两端都必须持有对应实际
  加载 generation 的 reader lease**（fail-closed，不允许静默降级为无 lease）：
  - old 通过 `SearcherPool::open_generation_with_required_lease` 只读加载并
    持有 lease（不修改 `CURRENT`、不新开扫描/抓取）；缺失/不兼容/非法会在
    启动失败，且失败不修改 `CURRENT` 或仓库；
  - new 在默认 `CURRENT` 路径先用 `open_current_with_required_lease` 只解析
    **一次** `CURRENT` 得到 generation id，再以该实际 generation 装载并取得
    lease（不会在 `open()` 之后再次读取 `CURRENT`）；显式 `--snapshot` 同样走
    `open_generation_with_required_lease`；
  - 任一端 lease 创建失败（例如 index 只读或 `.reader-leases` 注册表路径不可用）
    时启动直接失败并返回带原因的 error，不会出现“以为有 lease 实际无保护”的
    静默状态；失败路径会释放已取得的临时 lease；
  - 未启用 diff 的普通服务路径保持原语义不变：默认 `CURRENT` 用
    `SearcherPool::open`（不新增 lease），显式 `--snapshot` 用
    `open_generation`（lease 获取失败沿用既有 advisory 降级），不创建
    `.reader-leases` 注册表。
  - 运行期间两端 lease 在 `gc-plan --json` 的 `active_reader_information` 中
    可见（old 与 new 均为活跃 lease）；`CURRENT` 推进到新代后两端 lease 仍保持
    原 generation 不变；进程退出后 OS 文件锁释放，诊断不再把二者列为 active
    （遗留租约文件按既有 stale-lease 规则忽略）。
- 启动时一次性捕获两端身份与不可变 manifest（root / source_revision /
  workspace_repositories）；之后运行中移动 `CURRENT` 到新代（如 C）、改动
  工作树/HEAD 或生成新 generation 都不会改变固定 pair。请求不是快照发现或
  加载接口，不能改变 pair、打开 generation、选择 Git 路径或 revision。
  capabilities 的可选只读 `file_diff_pair` 仅暴露这两个 snapshot ID（无路径/
  凭据，未启用时省略），供 Web 面板在发请求前判断可用性。
- 授权仓库根沿用 history/blame：显式 `--root` / `ServerOptions.root` 优先；
  未显式传时使用已加载 serving snapshot 的 immutable manifest `root`；两者
  皆缺返回 `409 history_repository_unavailable`，绝不从 cwd/请求 root 推断。
- 未传 `--file-diff-old-snapshot` 时路由保持注册但处于禁用态：返回
  `409 file_diff_unavailable`（`retryable=false`），`capabilities.features.file_diff=false`，
  既有 `/api/v1/file`、`/api/v1/file/history`、`/api/v1/file/blame` 等路由
  照常服务（有测试）。

**请求**：必填 `old_snapshot_id`、`new_snapshot_id`、`path`。两个 pin 必须与
启动时捕获的 pair **逐端精确匹配**（old 对 old、new 对 new）：交换两端
（`old=new_pair`/`new=old_pair`）返回 `409 snapshot_mismatch` 并在错误信息
标明 swapped；当启动配置的 pair 两端不同时，未知 pin、同一端重复（两个 pin
相同指向配置 pair 的任一端）或任一端不匹配同样返回 `409 snapshot_mismatch`，
绝不回退到 CURRENT/HEAD/工作树/客户端 root，也不会自动交换。若运维显式把同一
个 generation 配置为两端（例如 `xref serve --snapshot B --file-diff-old-snapshot
B`），配置 pair 本身就是 B/B：请求 `old_snapshot_id=B&new_snapshot_id=B` 是
精确匹配，按 #81 实际 HTTP 语义返回正常 `200` 同快照 diff（两端 pin/commit
均为 B、`same_blob=true`、`hunks=[]`、`complete=true`）并原样透传，不新增
特殊能力或响应改写；除该配置 B/B 外的 pin（单 B、A/B、交换、padded 等）仍
返回 `409 snapshot_mismatch`。空或纯空白（含空格/tab/NBSP 等 Unicode 空白）
pin 为 `400 bad_request`；非空 pin 按原始字节逐字比较，**从不 trim**，因此
前后带空格/tab/NBSP 的非空 pin 仍为 `409 snapshot_mismatch`（不会命中固定
pair，也不会落到路径缺失错误）。
`path` 是与 history/blame 相同的规范化 repo-relative 路径（非空、`/`
分隔、无绝对路径/`..`/`.`/空段/反斜杠/控制字符、长度 <=4096；字面 colon 是
普通字符）。真实顺序：`path` 缺失/空在 pin 精确比较前即 400；非空 `path`
的规范校验（库内 `validate_path`）在 handler pin 精确比较/serving snapshot
检查/authorized root 解析之后，但先于库内 manifest recorded-commit
provenance/repository identity 校验与 Git 访问（因此非空非法 path + 错 pin
返回 409 `snapshot_mismatch`，而非空非法 path + dirty/legacy manifest 先
返回 400 `bad_request`；测试以实际 HTTP 行为证据为准）。

**严格 query 白名单与编码**：只接受 `old_snapshot_id`、`new_snapshot_id`、
`path` 三个参数；任何未知参数、预算参数（`max_lines`/`max_output_bytes`/
`timeout`/`timeout_ms` 等）、`root`/`repo`/`commit`/`revision` 等（含
percent-encoded 名称如 `max%5Flines`）一律 `400 bad_request`，不静默忽略。
参数名与 value 都严格做 percent-decode 与有效 UTF-8 校验：畸形 `%` 转义、
无效 UTF-8、重复已知参数、未知参数、预算/root/commit/revision 参数均
`400 bad_request`；校验只做合法性判定，不写回字段、不二次解码，保留标准
表单一次解码与 `+`→空格语义（与 §4.3 一致，例如 `path=src/liter%25ZZ.c`
命中 literal `src/liter%ZZ.c`，而 `path=src/liter%ZZ.c` 为 400）。
**严格 query 编码/白名单校验先于 pair availability**：未配置 pair 的进程
遇到未知/畸形 query 仍先返回 400；**pair availability 先于 handler 的
缺/空必填值检查**：合法三参数形式的 query 在未配置 pair 时直接返回 409
`file_diff_unavailable`（不先因缺 pin/path 报 400）。以上均先于 Git 调用。

**固定预算**：与 `FileDiffOptions::default()`（#80 默认）一致：
`context_lines=3`、`max_output_bytes=262144`（256 KiB）、`max_lines=2000`、
`timeout_ms=5000`；请求不可扩大、覆盖或关闭。`timeout_ms=5000` 是库内
Git 子进程预算，不是整条 HTTP 请求的 SLO。

**响应（200）**：

成功闭集恰为 **20 个顶层字段**（schema
`file-diff-response.schema.json`、独立 helper `check_file_diff_data_semantics`）：
`old_snapshot_id`、`new_snapshot_id`、`path`、`old_commit`、`new_commit`、
`old_blob`、`new_blob`、`same_blob`、`context_lines`、`max_output_bytes`、
`max_lines`、`timeout_ms`、`hunks`、`output_bytes`、`line_count`、`complete`、
`truncated`、`shallow`、`diff_note`、`incomplete_reasons`：

- `old_snapshot_id`、`new_snapshot_id`：实际固定 pair 的两端 pin（成功时与
  请求逐端一致、非空 opaque 字符串；配置 B/B pair 时两端相等合法）。
- `path`、`old_commit`、`new_commit`、`old_blob`、`new_blob`、`same_blob`：
  commits/blobs 为完整 lowercase 40/64-hex OID（严格全串，无尾 LF/大写/短
  OID）；`same_blob iff old_blob == new_blob`。
- `context_lines=3`、`max_output_bytes=262144`、`max_lines=2000`、
  `timeout_ms=5000`（固定预算 const）；`diff_note` 为固定生产
  `DIFF_SEMANTICS_NOTE`（"bounded same-repository same-path text diff for
  two clean pinned commits; fixed 3-line context, myers algorithm, external
  diff and textconv disabled; only same-mode regular UTF-8 non-NUL blobs; no
  renames/moves/copies/additions/deletions/mode changes; same blob yields no
  hunks; shallow is explicit incomplete"）。
- `hunks[]`：每项闭集 6 字段 `old_start`、`old_lines`、`new_start`、
  `new_lines`、`header`、`lines[]`。`header` 为原样 `@@ ... @@` 行（可带
  opaque function-context suffix）；独立解析 `@@ -start[,count] +start[,count] @@
  [suffix]`（省略 count=1；零 count/起点 0 按真实 unified diff 规则，不强制
  所有值 positive），解析出的四个数与 `old_start/old_lines/new_start/new_lines`
  精确相等。`lines[]` 每项闭集 4 字段 `kind`、`old_line`、`new_line`、`text`；
  `kind` 为 `context`/`deletion`/`addition`/`no_newline`；`old_line`/
  `new_line` 为 1-based 行号或 null（context 两侧非 null、deletion 仅
  old non-null、addition 仅 new non-null、no_newline 两侧 null）；`text`
  为库返回的该行 diff 文本（不含统一 diff 前缀与行尾 LF；CRLF 保留 CR），
  `no_newline` 行的 `text` 固定为 `"No newline at end of file"`。
- `output_bytes`、`line_count`、`complete`、`truncated`、`shallow`、
  `incomplete_reasons[]`（`output_byte_limit_reached`、
  `line_limit_reached`、`timeout_reached`、`shallow_repository`）。
- 不返回源码文件/索引全文、commit message、分页 cursor/next_* 或可续传字段。
- **same_blob 与 shallow 修正**：`same_blob=true` 时固定 `hunks=[]`、
  `line_count=0`、`output_bytes=0`、`truncated=false`；非 shallow 正常
  `complete=true`、`incomplete_reasons=[]`；**真实 shallow 仓库的 same_blob
  仍显式不完整：`complete=false`、`truncated=false`、`shallow=true`、
  `incomplete_reasons=["shallow_repository"]`（此前泛化的 complete=true 仅
  适用于非 shallow；以库同 blob 分支为准）**。

**局部静态不变量（schema/helper）**：hunk header 独立解析且数值匹配；每 hunk
行号按 header 起点连续且严格匹配 header 计数（context 两侧 +1、deletion 仅
old +1、addition 仅 new +1、no_newline 不消耗计数）；no_newline 必须紧跟在
耗尽其所标记 old/new 侧的 content 行之后（不可为首行/连续/未耗尽侧）；
hunks 完整、有序、不重叠且 `len(lines)>0`，且每个 hunk 至少含一条
`deletion`/`addition`（context-only/no_newline-only hunk 非真实 Git diff hunk，
schema `contains/minContains` 与 helper 均拒绝）；`line_count ==
sum(hunk.lines)` 且 `<=2000`（可显著小于 cap，因为截断按完整 hunk 粒度：首个
超限 hunk 被整体丢弃，`hunks=[]` 合法）；`output_bytes` 0..262144，非空
hunks/line_count>0 要求 `output_bytes>0`，`output_bytes==0` 强制空 hunks/
line_count=0；返回 hunk 的 raw stdout 必要下界
`sum(UTF8len(header)+1 + Σ(UTF8len(text)+2 regular / +3 no_newline))` 必须
`<= output_bytes`（line_limit 还需额外 `2*(2001-line_count)` 丢弃完整 hunk
记录字节，零返回时至少 4002）；文本 `text` 禁止 NUL/LF（schema pattern 拒绝
NUL）；固定同仓同路径同一 commit 不可能有两个 blob，故
`old_commit==new_commit => old_blob==new_blob`（same_blob=true），
`old_snapshot_id==new_snapshot_id => old_commit==new_commit`（并推出同 blob；
不同 commit 同 blob 仍合法）；no_newline marker 标记对应消费侧 EOF
（context 双侧、deletion old 侧、addition new 侧），跨 hunk 后续不得再消费已
标记 EOF 侧（后续该侧必须 count=0 且 start 恰为记录的实际 EOF 行号，不可锚到更远的 impossible 位置；另一侧内容/零范围允许，不误拒绝真实末尾插入/删除）；以半开偏移
`offset = start - (count>0 ? 1 : 0)` 定义首 hunk 两侧偏移相等、相邻 hunk
old gap == new gap（结合非重叠条件；零 count 用 `start` 偏移）；输入 blob
<=4 MiB 推出所有 start/行号/零计数边界 `<=4,194,304` 且非零 count hunk 末行
`start+count-1 <=4,194,304`（schema 数值上界 + helper 动态校验）；
`complete iff incomplete_reasons.empty`；`truncated iff` 含
output/line/timeout 之一；`shallow iff` 含 `shallow_repository`；
`incomplete_reasons` unique 且固定生产顺序
`[output_byte_limit_reached, line_limit_reached, timeout_reached,
shallow_repository]`；`output_byte_limit_reached` 且无 `timeout_reached`
要求 `output_bytes==262144`；`output_byte_limit_reached` + `timeout_reached`
仅允许 `output_bytes` 为 0 或 262144（0 不能含 hunks/line_count>0 或
`line_limit_reached`）；`timeout_reached` 且 0 bytes 要求空 hunks/
line_count=0 且无 `line_limit_reached`；`line_limit_reached` 要求
`output_bytes>0`；自然 EOF 恰好 262144 bytes 不要求 output reason；
`same_blob=false` 且空 hunks 要求至少一个 cap reason，`complete` 的
differing-blob 结果必须有完整 hunk 与正 output_bytes。

**原创/部分结果与 oracle 边界**：库输出字节/行数/超时预算触发时返回 `200` 且
`complete=false`、`truncated=true`、对应 `incomplete_reasons`；只包含完整
hunk（缺少必需 `\ No newline at end of file` 标记或截断的末 hunk 不返回），
`complete = incomplete_reasons.is_empty()`；shallow 仓库返回 `200` 且
`shallow=true`、`complete=false`、`truncated=false`、
`incomplete_reasons=["shallow_repository"]`（可与其他 cap reasons 按上述顺序
组合）。任何截断/不完整结果绝不标 `complete=true`，也绝不返回空
`200 complete` 伪装成功；无游标/分页。schema/helper 只证明局部形状/动态规则，
**不认证真实 Git provenance/content/attribution**：同仓 manifest/root、
recorded commits、tree mode/blob OID、blob UTF-8/NUL/4 MiB 限制、raw
`git diff --no-ext-diff --no-textconv --no-color --no-renames
--src-prefix=a/ --dst-prefix=b/ -U3 --diff-algorithm=myers OLD NEW --
literal-path` stdout 精确字节/文本与 hunk/行号归属、非 cap `output_bytes` 精确
原始长度必须由独立 raw Git `ls-tree`/`cat-file blob` oracle 核对；本地合法
替换（如另一合法 OID、协调重算的文本/坐标、不同 commit 同 blob 的另一合法
OID、output_bytes+1）只有 oracle context 能拒绝；上述局部不变量不把真实 raw
stdout 精确长度、Git OID/内容或实际 EOF 归属当成纯局部可证。`timeout_reached` 只测试上述可证局部规则，不虚构真实超时
触发；真实平台 fixture 使用 SHA-1 仓库，helper/schema 另以本地合法 64-hex
OID 正控验证 SHA-256 形状（不声称真实 SHA-256 仓库 HTTP 已跑）。

**错误映射（库 typed 错误透出）**：

- `400 bad_request`：缺/空/纯空白（`trim().is_empty()`）`old_snapshot_id`/
  `new_snapshot_id`/`path`、重复/畸形/未知/预算/root/commit query 参数、
  非法路径（`History(InvalidPath)`）。
- `409 file_diff_unavailable`：本进程未配置固定 pair
  （未传 `--file-diff-old-snapshot`）。
- `409 snapshot_mismatch`：两个 pin 交换、任一不匹配启动 pair（配置两端
  不同的 pair 上的同端重复/等 pin 亦属此列；配置本身 B/B 时 B/B 是精确
  匹配，不属此错误）、未知 pin、非空但前后带空白（ASCII 空格/tab/NBSP 等，
  不 trim、逐字节比较）pin 或与 serving snapshot 不一致；pin 精确比较先于
  路径/Git 访问，存在与缺失路径均保持 409。
- `409 snapshot_revision_unavailable`：任一端快照 dirty/unknown/legacy/
  非 Git 或 recorded commit 非法（`SnapshotRevisionUnavailable` /
  `InvalidCommitId`）。
- `409 file_diff_repository_identity_mismatch`：库 `RepositoryIdentityMismatch`
  （manifest root 缺失/与授权 root 不同/多仓 workspace manifest）。
- `409 history_repository_unavailable`：授权 root 不是单一 Git worktree
  top-level 或未配置（`History(NotGitRepository)`/无 root）。
- `409 history_repository_unsupported`：partial/promisor clone
  （`History(UnsupportedRepository)`）或无效 diff 配置
  （`UnsupportedConfiguration`：`diff.*` 除被 `--no-textconv` 禁用的
  textconv 键外、`core.autocrlf`/`core.eol`/`core.attributesFile`/
  `core.bigFileThreshold`、非空 `$GIT_DIR/info/attributes`、非空全局
  attributes 文件）。
- `409 file_diff_unsupported_change`：库 `UnsupportedChange`（添加/删除/
  rename/missing-both/纯权限或 mode 变化/symlink/非普通文件/仓库内
  `.gitattributes -diff` binary 属性）。
- `409 file_diff_non_text_blob`：库 `NonTextBlob`（NUL 字节或非法 UTF-8）。
- `409 file_diff_input_too_large`：库 `InputBlobTooLarge`（单端 blob > 4 MiB）。
- `409 history_object_missing`：缺 recorded commit/tree/blob 对象或不可读
  （`CommitUnavailable` / `MissingObject`）。
- `500 history_git_unsupported`：Git <2.45/无法解析版本
  （`UnsupportedGitVersion`）；`500 internal`：`GitCommand`、
  `MalformedOutput`、固定服务端选项校验失败（正常不可达）。

**顺序补充**：严格 query 白名单/编码校验（400）-> pair availability
（未配置 409 `file_diff_unavailable`）-> handler 必填 pin（Rust `trim()` 仅判
空白 400）-> path 缺失/空（400）-> pin 精确逐端比较（409 `snapshot_mismatch`）
-> serving snapshot == pair.new 检查（409）-> authorized root 解析（缺 root
409 `history_repository_unavailable`）-> 库 `validate_path`（非空 path 规范
400）-> manifest recorded-commit provenance / repository identity（409）->
effective diff/core config 与 partial/promisor 检查 -> tree/blob/text 校验与
Git diff。所有失败不 fetch/checkout/写工作树/写对象库/修改 CURRENT。

**只读与准入**：handler 仅做 query/参数/pin/root 校验，调用 #80
`pinned_file_diff_for_snapshots`，经既有 `run()` admission + `spawn_blocking`
执行（不在 async handler 直接跑 Git 子进程）；old 保留代 pool/reader lease 与
new serving pool/reader lease 均在固定 pair 生命周期内持有；不 fetch/checkout、
不写工作树/对象库、不重新实现 Git diff。

**测试**：

- `crates/xref-server/tests/file_diff.rs` 6 项真实临时 Git fixture + HTTP router：
  `file_diff_http_matches_library_for_fixed_pair_and_ignores_c_dirty_and_current_move`
  （真实路径 `src/中文 空格 file.c` A→B 多 hunk 与同 pair
  `pinned_file_diff_for_snapshots` 逐字段对拍；同 blob 无差异；无换行标记映射；
  追加 C 并移动 CURRENT + 脏工作树/untracked 后 pair 不漂移；交换/未知/错误
  pin 409；仓库/工作树字节不变；capabilities）；
  `file_diff_http_unconfigured_is_typed_unavailable_and_existing_routes_work`
  （未配置 409 file_diff_unavailable、capabilities false、既有 file/history
  正常）；`file_diff_http_validates_query_parameters_and_pins_strictly`；
  `file_diff_http_maps_change_text_config_and_identity_errors`（添加/删除/
  missing、NUL、`diff.context` 配置、身份不一致）；
  `file_diff_http_maps_dirty_legacy_non_git_and_missing_objects`；
  `file_diff_http_preserves_line_and_output_budget_truncation_and_shallow_partial`
  （实际 line cap 返回 200 partial line_limit_reached、256 KiB output cap
  返回 200 partial output_byte_limit_reached、shallow 200 shallow_repository，
  均与库逐字段一致且无游标）。
- `crates/xref-server/tests/file_diff_query_encoding.rs` 1 项：
  `file_diff_http_strictly_validates_query_keys_and_values_without_double_decoding`
  （literal percent/U+FFFD/double-percent/plus 正控；畸形转义/无效 UTF-8/
  畸形 key/重复/未知预算编码 key 400；畸形 query 在未配置 pair 前仍 400；
  仓库不变）。
- `crates/xref-cli/tests/file_diff_serve.rs` 10 项真实 `xref serve` 进程 +
  TCP HTTP/raw MCP + 只读 `gc-plan --json` 生命周期验证（前 5 项 #81，#170
  新增后 5 项）：
  - `cli_serve_file_diff_enables_fixed_pair_and_matches_pinned_diff`：默认
    `CURRENT` 为 new + `--file-diff-old-snapshot` 为 old；启动后 `gc-plan`
    显示 old/new 两端各 1 个 active lease；追加 C 并推进 `CURRENT` 后两端仍为
    原 A/B lease（不漂移、不出现 C lease），diff 仍按 A→B 返回、`new=gen_c`
    409；杀掉/退出进程后 `gc-plan` 的 active_readers 变为 0。
  - `cli_serve_file_diff_with_explicit_snapshot_leases_both_ends`：显式
    `--snapshot B` + `--file-diff-old-snapshot A` 的正对照，diff 200 且两端
    lease 可见，退出后释放。
  - `cli_serve_without_file_diff_pair_keeps_route_unavailable_and_existing_routes`：
    未启用 diff 时不创建 `.reader-leases`、`gc-plan` 报告 registry unavailable，
    路由 409 unavailable 且 file/history 正常。
  - `cli_serve_missing_file_diff_old_generation_fails_startup`：old generation
    缺失启动失败（CURRENT 不变，已取得的 new lease 释放）。
  - `cli_serve_file_diff_fails_closed_when_reader_lease_unavailable`：阻断
    `.reader-leases` 注册表路径时启用 diff 启动 fail-closed 报 reader lease
    错误；同一阻断下未启用 diff 的服务仍正常启动服务。
  - #170 新增：
    `mcp_stdio_file_diff_real_git_ab_c_tcp_oracle_boundaries_and_trace`
    （真实 `xref serve --snapshot B --file-diff-old-snapshot A` + raw MCP +
    直接 HTTP + 独立 Git diff oracle；多 hunk、无末尾换行、同 blob、NFC/NFD、
    中文/空格/`+`/`%`/colon literal 路径；C/CURRENT 推进与 dirty 工作树不影响
    已加载 pair；A→B 不同 pin 配置下同端/交换/未知/space/tab/NBSP padded
    两端任一 pin × 存在/缺失路径 409 + hint；本地非法含错 pair 零 GET；
    4096/4097 ASCII/UTF-8；
    二进制/unsupported add-delete-rename；disabled 409 file_diff_unavailable；
    恢复、repo/.git/HEAD 不变）；
    `mcp_stdio_file_diff_configured_same_pin_pair_passes_through_same_blob_200`
    （真实 `--snapshot B --file-diff-old-snapshot B` 配置 B/B pair：raw MCP
    `openxref_file_diff` 成功、`same_blob=true`、`hunks=[]`、old/new pin 与
    commit/blob 均为 B、完整 20 字段保真、恰一次 GET；A/B 不同 pair 上的
    同端重复 409 仍由上一项保持覆盖）；
    `mcp_stdio_file_diff_real_partial_missing_input_and_provenance_errors`
    （真实 max_lines/max_output_bytes partial 且无完整 hunk 时 `hunks=[]`、
    `same_blob=false`、`complete=false`；真实 >4 MiB input_too_large、shallow
    partial、missing object、dirty/legacy/非 Git、partial clone 标记）；
    `mcp_stdio_file_diff_real_git_trace_zero_growth_and_positive_control`
    （真实 `GIT_TRACE`：错误/padded 两端任一 pin/same/swapped × 存在/缺失路径
    零字节增长；正确 pair + 缺失路径正控增长且无 fetch/remote/checkout）；
    `mcp_stdio_file_diff_controlled_mock_backend_rare_states_and_validation`
    （明确标注非真实 Git 的受控 mock：401/404/409/500、空 hunk partial 不
    压平、响应 identity/budget/shape/type 校验及恢复）。
- Web 文件阅读页最小只读文本 diff 面板（#82，前端 `web/src/main.ts`）：
  仅在 capabilities `features.file_diff=true` 且 `file_diff_pair` 两个非空
  snapshot ID 存在、并且当前已加载文件 `snapshotId == file_diff_pair.new_snapshot_id`
  时可用；否则点击 `File diff` 只显示 typed 不可用状态（`diff_capability_unavailable`
  或 `diff_snapshot_not_pair_new`），**不发任何请求**。点击后仅发一次
  `GET /api/v1/file/diff`，query 恰为 `old_snapshot_id`/`new_snapshot_id`/`path`
  （path 使用 `encodeURIComponent`，不含预算/root/commit/snapshot_id），不重试、
  不从搜索/HEAD/错误文案拼 pin。面板显示 old→new 方向、两端 pin/commit、固定预算、
  有序 hunk（old/new 起止行与 header）及逐行两侧行号、`+`/`-`/context/
  no_newline 标记与文本（全部 `textContent`，不使用 `innerHTML`，`<`/`&`/`img`
  等按纯文本呈现）；区分同 blob、无完整可显示 hunk、完整、partial（按
  `incomplete_reasons` 分开展示 output/line/time cap 与 shallow，可同时出现并保留
  已返回完整 hunk）、typed 409（`snapshot_mismatch`/`file_diff_unavailable`/
  `file_diff_repository_identity_mismatch`/`file_diff_unsupported_change`/
  `file_diff_non_text_blob`/`file_diff_input_too_large` 等不同标题与
  `data-error-code`）及 400/500，不把截断/shallow 标完整也不伪造空成功。
  独立 `fileDiffToken` + 捕获 `viewEpoch`/`detailEpoch`/`currentPath`/`snapshotId`/
  两端 pin，切文件、关闭面板、Back/Forward、打开 history/blame/xref 均使旧请求
  失效；与 history/blame 面板互斥且不递增 viewEpoch/detailEpoch；文件阅读、搜索、
  history/blame、permalink 与 URL 语义保持不变。
  测试：`web/tests/xref-nav.spec.ts` 6 项 hermetic
  （`file diff is explicit...`、`file diff distinguishes same blob...`、
  `file diff maps typed 409...`、`delayed file diff response...`、
  `closing a pending file diff panel...`、`opening history while file diff is pending...`）
  加真实 `web/tests/file-diff-real.e2e.ts` 3 项（enabled A/B DOM 与同 pair HTTP
  逐字段、源码文本安全、history/blame 回归；same blob/real typed 409/real shallow
  partial；unconfigured 零请求），由 `playwright.real.config.ts` 的
  `test:ui:real` 运行。
- #223 契约 formalize 测试（`tools/test_api_v1_schema.py`
  `FileDiffContractHttpSchemaTest` 9 项）：真实 Git A/B/C（含 C 后移
  CURRENT、live HEAD dirty/untracked）与独立 raw `git diff --no-ext-diff
  --no-textconv --no-color --no-renames --src-prefix=a/ --dst-prefix=b/ -U3
  --diff-algorithm=myers OLD NEW -- literal-path` + raw `ls-tree`/`cat-file
  blob` 独立 parser/字节长度 oracle 逐字段对拍；完整多 hunk（含 hunk header
  opaque suffix）、同 blob 跨提交 A/B 与配置 B/B、无末尾换行 marker、CRLF、
  empty<->non-empty、中文/space/`+`/literal `%`/`%2B`/colon/4096/4097 字节
  path、单次 decode/双编码负控；真实 line cap（hunk 粒度 line_count<2000）与
  256 KiB output cap partial；真实 shallow same_blob（complete=false 仅
  shallow_repository）与 differing blob；严格 whitelist/duplicate/畸形/UTF-8、
  raw pin trim 只判空白/非空白不 trim、padded/swapped/same-end 409、path 缺失
  400 先于 pin 比较、非空 path 规范在 pin/root 后（并验证库内 validate_path
  先于 manifest provenance 的实际顺序）；未配置 409 unavailable/query 先于
  pair/pair 先于缺失值、既有 file/history 正常；dirty/unknown/legacy/非 Git/
  missing object/identity mismatch/diff.context/core.autocrlf/promisor/
  >4 MiB input；HEAD GET-fallback（同 status/content-type/content-length、
  真实空 body）与其它方法 405；双 reader lease（`gc-plan --json` 运行中
  {old,new}、退出后 0）；body schema/helper 正负控（含返回 raw 下界/
  line-limit 丢弃 hunk 下界、同 commit/pin 推出、跨 hunk EOF 侧、两侧 gap
  偏移、context-only、NUL、4 MiB 行号上界等局部反例与合法正控）、局部合法
  oracle-only 替换（OID/文本/header suffix/output_bytes）、64-hex/4096
  path/omitted count/zero-count 正控与 OpenAPI 第 23 路径/参数/错误/schema
  元数据测试。
  复现：`python tools/test_api_v1_schema.py FileDiffContractHttpSchemaTest`。
- 复现：
  `cargo test -p xref-server --test file_diff -- --nocapture`；
  `cargo test -p xref-server --test file_diff_query_encoding -- --nocapture`；
  `cargo test -p xref-cli --test file_diff_serve -- --nocapture`。

## 4.5 `GET /api/v1/file/history/pages`

固定快照、单 literal 路径文件历史的循环分页只读 HTTP 入口（#84），是 #83
`xref-index::history::{open_file_history_session_for_snapshot, FileHistorySession}`
的薄 HTTP/会话适配层；不重做 Git 扫描/预算/顺序语义，不新增 Web/MCP、目录
历史、跨仓、客户端任意加载旧代或全量历史，也不改 §4.2 的 `/api/v1/file/history`。

**启用与访问边界（仅 loopback）**：

- 默认禁用（`ServerOptions.file_history_pages=false`）：路由保持注册但返回
  `409 file_history_pages_unavailable`，`capabilities.features.file_history_pages=false`。
- CLI 仅通过显式 `xref serve --file-history-pages` 启用，且 `serve()` 要求
  `--bind` 解析为 loopback IP（`127.0.0.0/8` 或 `::1` 等 `IpAddr::is_loopback()`）；
  启用时绑定非 loopback 地址会直接启动失败，不扩大既有访问边界。程序化嵌入可
  用 `router_with_workers_and_file_history_pages(..., Some(FileHistoryPagesOptions))`
  显式构造等效 opt-in（测试/内嵌调用方负责同样约束监听地址）。
- `capabilities.limits` 如实报告生效的页大小/容量/TTL/session 预算值（默认：
  page_size 20，max 100；max_active_sessions 32；idle_timeout_ms 300000；
  max_lifetime_ms 1800000；commit_scan_limit 256；output_bytes_limit 262144）。
  这些是**服务端固定/构造选项**，HTTP 请求无法修改或扩大。

**两种请求形态与严格 query 白名单**：

1. **首次请求（无 `page_token`）**：必填 `snapshot_id`、`path`，可选
   `page_size`。`path` 为规范化 repo 相对 literal 路径（中文/空格/字面 `%`
   由客户端用 `encodeURIComponent` 编码一次）。`page_size` 必须是十进制整数
   且 `1..=100`（默认 20），`0`/超上限/非数字/`+1`/小数均 `400 bad_request`，
   不静默 clamp。仅接受这三个参数；`limit`/`max_commits_scanned`/
   `max_output_bytes`/`repo`/`root`/`commit`/`revision`/`cursor` 等未知/预算
   参数（含 percent-encoded key）一律 `400 bad_request`。缺/空 `snapshot_id`
   或 `path` 为 `400 bad_request`；`snapshot_id` 不匹配当前 loaded snapshot
   （含旧 pin）为 `409 snapshot_mismatch`；非法路径为 `400 bad_request`，在
   recorded commit 不存在的路径为 `404 not_found`。
2. **续页请求**：query 只允许 `page_token` 一个不透明标识，必填非空。与
   `snapshot_id`/`path`/`page_size` 组合、其它未知参数、重复 key 均
   `400 bad_request`；token 语法/格式非法或空为 `400 invalid_page_token`。
   续页不可更改 page_size 或预算，也不重新打开会话或回落到当前 pin/默认路径。

所有请求的 **key 与 value 都严格做 percent-decode + UTF-8 校验**（沿用
#78/#81 的 `percent_decode_query_component`）：畸形 `%`、非法 UTF-8、重复
decoded key（含编码变体）一律 `400 bad_request`；校验只判定，不写回字段，
不二次解码。空 query、重复参数、未知参数不会像 §4.2 那样被忽略。

**HTTP 方法语义**：本路由只接受 `GET`；`HEAD` 被显式拒绝为
`405 Method Not Allowed` + `Allow: GET`，且**零副作用**——不会落到 axum 默认
HEAD→GET 自动回退去执行有状态 handler（否则会真实打开/推进会话、消费
`page_token` 并剥掉响应体，导致白丢一页），也不打开会话、不预留容量名额、
不推进 `next_seq`、不消费 token、不运行任何 Git 命令。首次与续页位置的 HEAD
都返回同一 405 + `Allow: GET`，随后对同一位置 GET 仍成功且分页拼接不变。
既有无状态只读 GET（one-shot history/blame/diff 等）本票不改。

**固定 pin、预算与只读**：

- **非空 `snapshot_id` 精确逐字节比较（#176 窄修）**：仅以
  `trim().is_empty()` 判断空白必填 400；原始非空 pin 不再 trim 地用于 loaded
  snapshot 精确比较与 `check_snapshot`，空白包裹/错 pin 在 root/Git 访问、容量
  预留与会话创建前返回 typed `409 snapshot_mismatch`，不会打开会话或消耗容量。
- 首次请求在已加载 generation 的 immutable manifest `source_revision`
  （clean/git/完整 commit）与规范化 literal path 上打开 #83
  `FileHistorySession`；会话由 `open` 一次性绑定 canonical 绝对 repo 根、固定
  commit、path 与预算。root 仍沿用 §4.2 的固定授权 root/loaded manifest root
  规则，HTTP 无 `root`/`repo`/`commit` 参数；请求不会读 live HEAD、CURRENT
  或工作树内容，发布新 generation、移动 CURRENT、推进 HEAD 或弄脏工作树后，
  已加载 server 与已建立会话仍只返回原 pin 的结果。
- 会话累计预算固定为 #83 默认
  `FileHistorySessionOptions { max_commits_scanned: 256, max_output_bytes: 262144 }`
  （不在 query 暴露，不能扩大）；服务端可将生效上限配置为更严格值并反映在
  capabilities（默认值即为生产值）。会话 page_size 在首次请求确定后全程固定；
  小页大小不能绕过累计 scan/output 预算。
- 响应 `200` **原样透出** #83 语义，不压平/改名：
  `snapshot_id`、`recorded_commit`、`path`、`page_size`、
  `max_commits_scanned`、`max_output_bytes`、`entries[]`（字段与 §4.2
  `FileHistoryEntry` 相同）、`commits_scanned`、`output_bytes`、`has_next`、
  `range_exhausted`、`complete`、`truncated`、`shallow`、
  `renames_followed=false`、`rename_boundary_note`、`incomplete_reasons[]`
  （`commit_scan_limit_reached`/`output_byte_limit_reached`/
  `shallow_repository`，可并存）以及 `next_page_token`（`has_next=true` 时为
  下一位置的不透明 token 字符串；终态为 `null`）。
- `commits_scanned`/`output_bytes` 是 #83 的**会话累计 consumed** 语义：
  成功页上等于已交付累计值；输出上限页中已拒绝的 entry 不计 output_bytes，
  但扫描计数保留；`has_next=false` 不代表完整（`complete` 仍取决于
  `range_exhausted` 且 `incomplete_reasons` 为空）。扫描上限、1 字节输出
  上限等 partial 均返回 `200` + `complete=false` + 原因，绝非空成功；shallow
  页面 `truncated=false` 但 `complete=false`。会话结束时（`has_next=false`，
  无论完整/shallow/scan/output cap）返回 `next_page_token: null` 并立即清理
  服务端会话。

**不透明标识与会话语义**：

- `next_page_token` 是进程内随机 128-bit session id + 位置序号 + 以进程随机
  256-bit 密钥计算的 blake3 keyed MAC（绑定 session id、位置序号、
  `snapshot_id` 与 `path`），客户端不可猜测、不可伪造、不可构造跨 pin/跨路径
  访问。服务端仅在内存保存会话（无持久化、无磁盘/URL cursor、不写索引）；
  token 不含本地 repo root/凭据，也不序列化 `FileHistorySession`。
- 续页时服务端校验 token 语法、session 存在、loaded snapshot 与 session 绑定
  snapshot 相同、MAC 与 session 绑定的 snapshot/path/position 一致、位置序号
  等于当前待消费位置；任一绑定不匹配/被篡改返回 `409 file_history_page_mismatch`，
  不重开会话、不消费页、不回落到其它 pin/path。把目录分页 token（`dhp1:`）
  用于本路由也显式返回 `409 file_history_page_mismatch`（不消费页；合法
  `fhp1:` token 的既有行为不变），详见 §4.7。
- **会话级单次消费与并发**：每会话有一把进程内互斥锁（只在该会话的
  `next_page` Git 工作期间持有；全局 session map 锁只在查找/插入/删除/清理
  短临界区持有，Git 工作不占全局锁），且每个 token 仅对应一个页位置。
  同位置重复/并发请求：**至多一个**成功返回该页（`200` + 新
  `next_page_token`）；其它同位置请求不会消费下一页，明确拒绝为
  `409 file_history_page_conflict`。若获胜请求消费的是终态页（已清理会话）或
  过期/被清理，则旧 token 返回 `410 file_history_page_unavailable`。所有请求
  仍经既有 `run()` admission + `spawn_blocking`。
- **结束/失败/过期/重启清理**：终态页、#83 页中 Git/对象失败（如缺对象）都会
  立即从 map 删除会话；失败请求将 #83 typed 错误映射为对应 HTTP 错误
  （如 `409 history_object_missing`），**不返回空成功页或 `complete=true`**；
  之后重放该 token 返回 `410 file_history_page_unavailable`。服务重启后所有
  旧 token 因随机 session map/密钥失效，统一返回 `410 file_history_page_unavailable`
  （明确 typed 不可用，不回落/不重开）。

**容量、空闲过期与最长存活**：

- 活跃会话数上限默认 32（含进行中的首次请求预留名额；初始并发也不会超限）。
  满容量时新的首次请求立即返回确定性的
  `429 file_history_pages_capacity_reached`（`retryable=false`，不执行 Git、
  不返回随机失败/部分页）；已有会话续页与完成/过期释放名额后恢复。
- 每会话有 `idle_timeout_ms`（默认 300000ms，上次成功返回页后计时）与
  `max_lifetime_ms`（默认 1800000ms，自创建起绝对上限，续页不延长）。每个
  请求进入 store 时惰性清理满足 `now - last_used >= idle` 或
  `now - created >= max_lifetime` 的会话；过期 token 返回
  `410 file_history_page_unavailable` 并释放容量。续页在取得会话锁之后重新
  取时判过期，并在非终页成功后用**完成时刻**刷新 `last_used_ms`；Git/处理耗时
  不会被算成客户端下一次空闲等待，`created_ms` 与最长寿命仍按创建计算。时钟/
  短 TTL/容量可通过 `FileHistoryPagesOptions` 注入（测试用假时钟确定性推进，
  无 sleep 竞态）。

**错误映射**：

- `400 bad_request`：缺/空必填参数、非法 `page_size`、未知/重复/预算/root/
  commit/revision 参数、畸形 percent/UTF-8、续页附带额外参数、非法 `path`
  （`HistoryError::InvalidPath`/`InvalidLimit` 等）。
- `400 invalid_page_token`：续页 token 语法/格式非法或空。
- `404 not_found`：路径在 recorded commit 不在（`PathUnavailable`）。
- `409 snapshot_mismatch`：首次 `snapshot_id` 不匹配 loaded snapshot。
- `409 file_history_pages_unavailable`：本进程未显式启用该路由。
- `409 file_history_page_mismatch`：token 绑定 snapshot/path/position 被篡改
  或不匹配（不重开/不回落/不消费页）。
- `409 file_history_page_conflict`：同位置 token 已被消费/并发重复请求失败
  （不消费后续页；终态已清理则可能为 410）。
- `410 file_history_page_unavailable`：token 未知、已过期、已过最长存活、
  已终态/失败清理、被容量清理或服务重启后不可用。
- `429 file_history_pages_capacity_reached`：活跃会话达到上限（确定性拒绝）。
- `503 busy`：既有 admission queue timeout（`retryable=true`，带
  `Retry-After: 1`；不隐式重试）。
- 既有 #70/#83 映射：`409 snapshot_revision_unavailable`（dirty/unknown/
  legacy/非 Git 快照）、`409 history_repository_unavailable`（非 Git/未配置
  root）、`409 history_repository_unsupported`（partial/promisor 等）、
  `409 history_object_missing`（缺 commit/祖先/tree/object，含分页中途失败）、
  `500 history_git_unsupported`（Git <2.45 或版本不可解析）、`500 internal`
  （malformed commit/Git 命令失败/会话锁异常）。
- 错误响应沿用共享 `{error,code,retryable}` envelope（`retryable` 仅 503
  `busy` 为 true）；`docs/api/schemas/error.schema.json` enum 已加入上述新
  code。审计覆盖：不新增/改变 one-shot 错误。

**机器可验证契约（#180）**：`docs/api/openapi-v1.yaml` 的
`GET /api/v1/file/history/pages` 与 §4.7 目录路由共享
`docs/api/schemas/history-pages-response.schema.json`（闭集 18 字段）+
`history-pages-entry.schema.json`（闭集 7 字段），请求使用显式 structured
query oneOf `history-pages-query.schema.json`（初始
`snapshot_id`+`path`+可选严格整数 `page_size` 1..100 默认 20；续页 only
`page_token`），并逐状态约束真实错误 code/retryable + HEAD `405`/`Allow: GET`
非 JSON 空体零副作用。HTTP 实测补充：`page_size` 解码后必须是纯 ASCII 数字
（允许前导 `0`，如 `020` -> 20；`%32` -> 2；带符号/空白/小数/空/越界仍
400）；空/纯空白/语法畸形 `page_token` 为 `400 invalid_page_token`，与其它
参数混用为 `400 bad_request`；合法 token（含其 key）可被 percent-encode
一次，二次编码为 `invalid_page_token`；HTTP adapter 没有额外的 4096 字节
token 长度规则（超长但语法非法仍是 `invalid_page_token`，不是独立 code）。
字节长度、跨字段比较、原始 transport 限制及合法 partial/token 组合详见
`docs/api/schema-contract.md` §Fixed-snapshot paged history contract。公开
样例只用虚构不可用 token `example-token-not-live`，不记录真实 session token。
真实 HTTP schema 测试（production defaults）在
`tools/test_api_v1_schema.py`；受控低 cap/短 TTL/假时钟/router 选项用例仍由
下列 #84/#96 Rust 测试覆盖。

**测试**：

- `crates/xref-server/tests/file_history_pages.rs` 8 项真实临时 Git +
  HTTP router/TCP 用例：
  1. `file_history_pages_disabled_opt_in_capabilities_and_strict_query_encoding`
     （默认禁用 409、capabilities feature/endpoint/limits、既有 one-shot 回归、
     首次/续页严格白名单与编码/重复/未知/预算/root/commit/revision 拒绝、
     错 pin/path、literal `%`/中文/空格路径、token 篡改/未知/空/重复/终态清理）；
  2. `file_history_pages_match_library_oracle_for_single_and_multi_pages_and_original_pin`
     （page_size 1/3/4 每页逐字段与 #83 固定 SHA library page 对拍、页拼接
     entries 等于一次性 oracle、同位置旧 token 409 且不消费下一页、首屏后
     发布新 generation/移动 CURRENT/改脏工作树仍只读原 pin、终态后旧 token 410）；
  3. `file_history_pages_scan_cap_output_cap_and_shallow_are_explicit_and_cleaned`
     （scan cap 分页：页1正常、页2 bounded 末尾显式 partial/无 token/清理；
     output cap 1 字节空 partial 非 complete；真实 `.git/shallow` 每页
     shallow partial 且非 truncated/非 complete，均与 #83 library 对拍）；
  4. `file_history_pages_missing_object_failure_is_typed_and_cleans_session`
     （分页中途删缺对象返回 409 history_object_missing、无 entries/complete，
     会话清理后重放 token 410 不可用，不返回空成功）；
  5. `file_history_pages_expiry_capacity_and_terminal_cleanup_use_injected_clock`
     （假时钟验证 max_active=2 满容量重复 429、同位置旧 token 409、idle 到期
     410 释放容量、max lifetime 到期 410（含 idle 未到场景）、终态清理释放
     max_active=1 名额）；
  6. `file_history_pages_concurrent_duplicate_token_yields_one_page_and_one_conflict`
     （同 token 并发续页恰一个 200 + 一个 409 conflict；获胜新 token 继续取完
     余页，拼接 entries 无重无漏等于固定 SHA oracle）；
  7. `file_history_pages_head_is_405_allow_get_without_side_effects_over_real_tcp`
     （真实 loopback TCP + max_active_sessions=1：首次 HEAD 405 + `Allow: GET`
     且零 body，随后 GET 仍 200（若 HEAD 执过 GET handler 创建会话会 429）；
     容量被占用时 HEAD 首次仍 405 而非 429；续页位置 HEAD 405 + Allow GET 后
     同 token GET 仍返回第 2 页，继续到终态拼接 entries 等于固定 SHA oracle）；
  8. `file_history_pages_idle_deadline_uses_completion_time_not_request_start`
     （脚本注入时钟：第 2 页 t=1020 开始、t=1120 完成跨过 100ms 旧空闲窗口，
     完成时刻刷新 `last_used_ms`，紧接 t=1130 第 3 页仍成功；旧实现按开始时刻
     刷新会误 410；真实 idle/max-lifetime 过期由第 5 项覆盖）。
  复现：`cargo test -p xref-server --test file_history_pages -- --nocapture`。
- `crates/xref-cli/tests/file_history_pages_serve.rs` 3 项真实 TCP `xref serve`
  进程用例：
  1. `cli_serve_file_history_pages_requires_loopback_and_explicit_opt_in`
     （`--file-history-pages --bind 0.0.0.0` 启动失败含 loopback 原因；默认禁用
     route 409 + capabilities false + one-shot 200；显式启用 loopback 后
     capabilities true/limits、literal `%`+中文+空格路径首屏 complete）；
  2. `cli_serve_file_history_pages_head_is_405_allow_get_without_consuming_page`
     （真实 TCP `xref serve`：首次 HEAD 405 + Allow GET 后 GET 首屏仍正常；对活跃
     续页位置 HEAD 405 + Allow GET 后，原 token GET 仍返回第 2 页，后续到终态
     逐页对拍 #83 固定 SHA library page 且拼接 entries 等于 oracle）；
  3. `cli_serve_file_history_pages_real_tcp_matches_oracle_trace_current_move_and_restart`
     （真实 serve + 真实 Git：page_size=1 四页逐字段对拍 #83 固定 SHA library、
     首屏后发布新 generation/移动 CURRENT/改脏工作树继续旧 pin；多页 page_size=3
     对拍；`GIT_TRACE` 证明整会话仅一次 `rev-list`、每 commit `diff-tree` 恰一次、
     仅命中 3 commit `cat-file commit` 恰一次且无 fetch/HEAD；既有 one-shot
     HTTP 回归与旧 pin 409；停止并重启 server 后旧活跃 token 410 unavailable，
     新 server 新 CURRENT pin 会话正常）。
  复现：`cargo test -p xref-cli --test file_history_pages_serve -- --nocapture`。
- 既有回归：`cargo test -p xref-server --test file_history -- --nocapture`
  5 项保持通过；`cargo test -p xref-index --test git_history_paged` /
  `git_history_paged_trace` #83 库语义不变。
- Web 文件历史面板「加载更多」（#85，前端 `web/src/main.ts` / `style.css`）：
  仅当 capabilities `features.file_history_pages=true` 且已渲染文件
  `snapshotId === 当前 pin` 时使用本路由；否则回到 #75 一次性
  `/api/v1/file/history`（未启用/不可用时不请求本路由）。进入文件本身不请求
  历史，只有点击 `File history` 才发首次请求，query 严格只有 `snapshot_id` +
  `path`（省略 page_size 用服务端默认 20；不携带预算/root/commit）；每次显式
  点击 `Load more`（`.file-history-more`）只发一页 `?page_token=...` 请求，
  不自动扫后续页；同步置 in-flight + disabled，双击/重复点击被忽略。独立
  `fileHistoryPageToken` + 捕获 `panelToken/viewEpoch/detailEpoch/currentPath/
  snapshotId/next_page_token` 校验分页会话；切文件、切快照、关闭后同路径重开、
  Back/Forward、打开其它面板都使旧成功与旧错误失效，重开同路径必须创建新会话
  新 token，绝不复用旧 `page_token`，旧响应不能改面板/URL/标题。已显示条目
  只按返回顺序追加（不重排不去重），响应 `snapshot_id`/`path` 不符按
  `snapshot_mismatch` 处理；状态明确区分空页（首屏空 `.file-history-empty`
  或后续 `.file-history-page-empty`，保留已加载条目）、`complete=true` 终态
  （`.file-history-complete`，无 Load more）、partial（`.file-history-partial`
  中 `.file-history-partial-scan` / `-bytes` / `-shallow` 分开且可并存，
  保留已显示条目，`has_next=true` 时仍可 Load more，终态 partial 不显示
  Load more/complete）、409（`file_history_page_conflict` /
  `file_history_page_mismatch` / `file_history_pages_unavailable` /
  `snapshot_mismatch`）、410（`file_history_page_unavailable`）、400
  (`invalid_page_token`) 与通用/网络失败，均以 `.file-history-page-error`
  `data-error-code` + 不同标题展示。失败不自动重试同一 token、不混拼两次
  会话，保留已显示条目并提供显式 `Restart history`（`.file-history-restart`）。
  同文件同 pin 的 Restart 是**面板内新会话**：重新加载中/失败时旧条目保持
  可读，状态区标明 `.file-history-restart-loading` / 更新错误说明，旧标识已
  清空且不得继续；再次 Restart 可重试；只有新首屏**成功**后才以整体替换
  （`.file-history-entries` 原子替换为新首屏，不追加到旧会话/不重复；失败
  不清空旧列表）。Restart 在途时同 path/snapshot/epoch/detail 的
  `File history` 再次点击命中统一在途守卫（loading / load-more inFlight /
  restarting）直接忽略：不重建面板、不发第二个首屏请求、不推进身份、不清空
  旧列表；Restart 期间 `nextToken=null` 且 Load more 隐藏/不可用。跨文件、
  跨 pin、关闭后重开、Back/Forward 等导航场景仍按既有失效语义立即丢弃旧列表，
  不套用同会话保留；失败终态（非在途）的显式重开保持可用。
  **焦点**：Load more 在途使用 `aria-disabled="true"`+`aria-busy="true"`（不用
  原生 disabled）保持可聚焦并忽略重复点击/Enter；成功重建按钮后仅当焦点
  原本在该分页入口时把焦点移到新按钮；终页/错误时若焦点仍在面板内操作区，
  分别落到面板状态区或 `.file-history-restart`，不把键盘用户扔到 `<body>`；
  若响应回来前用户已把焦点移到别处（如 Close 或正文），不抢回焦点。
  既有 #75 一次性历史、blame/diff 面板、搜索、permalink、键盘/链接行为保持
  不变。
  测试：`web/tests/xref-nav.spec.ts` 新增 11 项 hermetic（严格查询/顺序追加/
  双击单请求/空终页/complete；未启用回退 #75；scan/byte/shallow partial 并存；
  409/410/400/500 映射+无自动重试+Restart 首屏替换；续页失败→Restart 失败
  仍保留 20 条+错误→再次 Restart 成功仅原子替换新 20 条；Restart 在途连点
  File history 只发一条首屏请求且保留旧 20 条/释放成功只替换一次，关闭重开
  与跨文件仍正常重建；Enter 连续翻页保持焦点/在途忽略重复/终页焦点留面板；
  响应前焦点移走不被抢回/错误焦点落 Restart；延迟旧续页切文件+Back 丢弃且
  跨文件不保留旧列表；关闭同路径重开丢弃旧成功且用新 token；旧错误不覆盖
  重开面板），全套 `npm run test:ui` 131 passed；新增真实
  `web/tests/file-history-pages-real.e2e.ts` 4 项（40 hits+prelude 真实
  Git/HTTP/Git log 对拍 + 三连击只发一次续页 + 20+20+空终页 complete +
  Enter 终页焦点留面板；真实 shallow partial + 未启用 legacy 回归；延迟真实
  续页在切文件/Back/同路径关开丢弃、跨文件立即不保留旧列表；服务重启真实
  410 保留条目 + 首次 Restart 失败仍保留 20 条且期间连点 File history 零
  额外首屏请求 + 再次 Restart 新会话），加入 `playwright.real.config.ts`，
  `npm run test:ui:real` 运行。

## 4.6 `GET /api/v1/directory/history`

固定快照单目录 first-parent 历史的只读 HTTP 入口（#93），是 #92
`xref-index::history::directory_first_parent_history_for_snapshot` 的薄 adapter：
不重排/过滤条目、不扫 store 表、不重做 Git 树比较/预算语义；不做 Web、分页/
cursor、跨项目、目录 rename 跟随；不改 §4.2 `/api/v1/file/history`、§4.5
`/api/v1/file/history/pages` 或其它 API。

**请求与严格 query 白名单**：仅 `GET`；必填 `snapshot_id` 与 `path`，可选
`max_commits_scanned`（省略默认 256，范围 1..=4096）与 `max_output_bytes`
（省略默认 262144，范围 1..=1048576）。只接受这四个参数；未知参数
（`limit`/`cursor`/`next_page_token`/`repo`/`root`/`commit`/`revision` 等，含
percent-encoded 名称如 `max%5Flimit`）、重复 key（含编码变体）一律
`400 bad_request`。所有 key 与 value 都严格做一次 percent-decode + UTF-8
校验（畸形 `%`、无效 UTF-8、空/缺必填参数为 `400 bad_request`）；校验只判定
不写回字段、不二次解码，保留标准表单一次解码与 `+`→空格语义（如
`path=src/liter%2525dir` 解码为字面 `src/liter%25dir`，不二次解成
`src/liter%dir`）。校验在 admission/`run()` 与任何 Git 调用前执行。预算值必须
是严格十进制整数（仅 ASCII 数字），前导零按十进制数值解析并在响应中回显数值
（如 `000256`→`256`），`0`、超上限、非数字、`+1`/`%2B1`、小数、负数、空值或
溢出均 `400 bad_request`；**不静默 clamp**。`snapshot_id` 空/缺失
或 `path` 缺失/空/非法（`InvalidPath`）为 400；非空 `snapshot_id` 按原始字节
逐字比较（**从不 trim**），前后空格/tab/NBSP 包裹的 pin 即使去空白后等于
loaded pin 也是 `409 snapshot_mismatch`，且先于授权 root/路径/Git 访问，存在
与缺失目录一致（#167 同口径窄修，#174 补测试；纯空白/空 pin 仍按既有规则
`400 bad_request`，`#226` 真 HTTP/Git 负控与 `GIT_TRACE` 零命令 trace 复核）。

**固定快照、授权根与只读约束**：`snapshot_id` 必须等于当前已加载 snapshot
（旧/错 pin 返回 `409 snapshot_mismatch`，绝不切换 reader、不回落 CURRENT 或
另一代）。只从当前已加载 immutable manifest 的 `source_revision` 取 clean git
固定 commit（dirty/unknown/legacy/非 Git 返回 `409 snapshot_revision_unavailable`），
不读取 live HEAD/CURRENT/工作树；请求没有任何 repo/root/commit 参数，也不执行
rename 跟随。授权 Git 根沿用 §4.2：显式 `--root` / `ServerOptions.root` 优先，
未显式传时回退到已加载 immutable manifest 的非空 `root`，两者皆缺返回
`409 history_repository_unavailable`；非单一 Git top-level 同样 409
`history_repository_unavailable`，partial/promisor clone 为 `409
history_repository_unsupported`。复用 #92 的 Git >=2.45、`GIT_NO_LAZY_FETCH=1`、
literal pathspec、只读固定 shape `rev-list --first-parent`/`ls-tree`/`cat-file`
白名单与 no fetch/checkout/写对象库保护；仅调用
`directory_first_parent_history_for_snapshot(&repo_root, &manifest, path, options)`。
直接比较的 distinct tree OID 缺失（含锚点目标目录 tree 对象被删）为 typed
`MissingObject` → `409 history_object_missing`，不伪造 200 空历史；缺祖先
commit/tree 对象同理。`path` 必须是非根规范 repo 相对目录且在锚定 commit 为
tree：普通文件/symlink/gitlink 或缺目录返回 #92 `DirectoryUnavailable` →
`404 not_found`（`error` 文本含 “not a tree”/“does not exist”），绝不转成
200 空。路径中的中文/空格/字面 `%`/`+`/`%2B`/`_`/`*`/`[1]` 与 NFC/NFD
字节序列按一次解码后的字面处理，不做 trim/glob/Unicode 归一化；相邻合法路径
（如 `area` 与 `areax`）按一次解码后的完整规范路径区分。

**HTTP 方法语义**：`HEAD /api/v1/directory/history`（无论 query/pin 是否合法）
显式返回 `405 Method Not Allowed` + `Allow: GET`、空 body、零副作用；不落到
axum HEAD→GET 自动回退，不进入 admission/`spawn_blocking`、不启动历史工作、
不运行任何 Git 命令；随后 GET 结果不受影响。

**响应（200）**：原样透出 #92 语义，不压平/改名/重排：
`snapshot_id`（实际 loaded pin，成功时等于请求）、`recorded_commit`（固定
锚定 commit）、`path`（规范相对目录路径，不返回本地仓库绝对路径/root）、
`max_commits_scanned`、`max_output_bytes`、`entries[]`（与 §4.2
`FileHistoryEntry` 相同的 commit/parents/author_name/author_email/author_time/
committer_time/subject 元数据，不含文件 diff）、`commits_scanned`、`output_bytes`、`has_next`、
`range_exhausted`、`complete`、`truncated`、`shallow`、`renames_followed=false`、
`rename_boundary_note`、`incomplete_reasons[]`（顺序固定为
`commit_scan_limit_reached`、`output_byte_limit_reached`、`shallow_repository`，
可并存）。不产生 `next_page_token`/`cursor`/`next_cursor`；没有续页语义。
预算/浅仓触发时仍返回 `200` + `complete=false`（partial 不是错误），既有真实
组合规则如下（`#226` OpenAPI/schema/checker 与独立 raw Git oracle 逐项验证，
不施加不可观察的原始 Git stdout 精确等式）：

- `complete = range_exhausted && incomplete_reasons.is_empty()`；因
  `range_exhausted=false` 必伴 `has_next` 或 `commit_scan_limit_reached`，等价于
  `complete == incomplete_reasons.is_empty()`。完整历史必须非空 `entries`（在
  锚定 commit 存在该目录时，完整首父链必到达一次 tree 创建/根变化）。
- `range_exhausted = bounded_sequence_end && !has_more_ancestry`，
  `has_next = !bounded_sequence_end`（扫描因 output cap 在窗口内提前停止时为
  true；没有续页 token/cursor）。`truncated = commit_scan_limit_reached ||
  output_byte_limit_reached`；`shallow = shallow_repository`。
- scan cap 恰覆盖完整首父链 `S` 个提交 => `complete=true`、`range_exhausted=true`、
  `has_next=false`、`commits_scanned=max_commits_scanned=S`、无 reason；`S-1`
  cap => `range_exhausted=false`、`has_next=false`、`truncated=true`、
  `commit_scan_limit_reached`，窗口内无 tree 变化时可为空 `entries`/
  `output_bytes=0`。
- output cap 恰等于返回 entries 的 compact JSON 字节和 => complete；少 1 字节
  时最后一个 changed entry 被整条拒绝（其 commit 仍计入 `commits_scanned`，
  `output_bytes` 不计该条），`truncated=true`/`output_byte_limit_reached`。
  output cap 在窗口最后一个提交触发时 `has_next=false`：若未切掉更老祖先则
  `range_exhausted=true`（仍 `complete=false`/`truncated=true`）；若同时切掉
  更老祖先则 `range_exhausted=false` 且 reasons 按固定顺序同时含
  `commit_scan_limit_reached`、`output_byte_limit_reached`。1 byte cap 返回空
  entries partial（`has_next` 由是否仍在窗口内决定）。
- shallow-only：`shallow=true`、`truncated=false`、`complete=false`、
  `incomplete_reasons=["shallow_repository"]`，可短于窗口；shallow 边界提交自身
  的 raw parent header 非空时绝不当根创建记录。scan/output 与 shallow 可并存，
  reasons 固定顺序为 `commit_scan_limit_reached`、
  `output_byte_limit_reached`、`shallow_repository`（去重）。
- `incomplete_reasons` 仅上述三值且固定顺序；`entries` 的 commit OID 身份页内
  唯一、长度 `<= commits_scanned`，`1 <= commits_scanned <= max_commits_scanned`；
  `output_byte_limit_reached` 要求至少一个被拒绝的 changed commit（即
  `len(entries) < commits_scanned`）；`has_next` 要求
  `commits_scanned < max_commits_scanned`；`commit_scan_limit_reached` 要求
  `commits_scanned == max_commits_scanned`、`has_next=false`、
  `range_exhausted=false`。
- 局部可证明的格式/身份约束（`#226` 复审补强）：`snapshot_id` 必须含至少一个
  Rust/Unicode White_Space 集合外的字符（schema `snapshot_id` pattern 与 helper
  复用 `file_history_rust_trim` 等价判定 Rust `trim().is_empty()`；纯空白拒绝，
  非空 raw pin 仍不 trim、不改变逐字节比较口径，且不额外禁止非空 id 中的 CR/LF）；
  `recorded_commit`、所有 entry `commit` 与所有 parent OID 必须使用同一摘要长度
  （纯 40-hex SHA-1 或纯 64-hex SHA-256；schema allOf 与 helper 均拒绝混用，同一
  rev-list 不会混用格式）；若 `recorded_commit` 出现在 `entries` 中必须位于第 1 条
  （扫描从 `recorded_commit` 开始，即便前面/中间有未变化 commit 也成立）；当
  `len(entries) == commits_scanned`（所有被扫描 commit 都返回 entry）时
  `entries[0].commit` 必须等于 `recorded_commit`。另一方面，`recorded_commit` 的
  same-path tree 未变化时即使 `complete=true` 也可合法缺席于 entries（gap：
  `entries < commits_scanned`，例如后续 D 只改 unrelated 文件；不得强制 complete
  必须包含 recorded_commit）。不强制完整祖先/parent graph 闭合（Git graft 可改变
  遍历，gaps 与真实顺序/归属由独立 raw Git oracle 验证）。

**机器可验契约（#226）**：既有 `GET /api/v1/directory/history` 的已实现行为归档于
`docs/api/openapi-v1.yaml`（`operationId=getDirectoryHistory`，OpenAPI 路径集
23→24，仅补既有路径不改生产行为）、Draft 2020-12
`docs/api/schemas/directory-history-response.schema.json`（闭集 16 顶层字段与
7 字段 `FileHistoryEntry` entries、const note/flags、bounds、reason enum/
uniqueness、flag/reason 耦合）以及 `tools/test_api_v1_schema.py` 的
`check_directory_history_data_semantics`（精确 `serde_json::to_vec` 字节和、
计数/唯一身份/flag/reason 顺序耦合、非空 snapshot 空白规则、统一 OID 摘要长度、
`recorded_commit` 首行身份规则、原始未 trim pin 上下文；保留真实 D gap
recorded 缺席 complete 正控；不认证真实 Git ancestry/tree/OID/metadata 归属，
不强制完整祖先闭合）和 `DirectoryHistoryContractHttpSchemaTest`
（真实 Git A/B/C/D 固定 clean 代 + 独立 raw Git `rev-list --first-parent
--max-count` + 树 OID `ls-tree` + raw `cat-file commit` 解析 oracle；merge/
side-only/创建/删除/重建/rename 边界/中文空格 `%2B` `+` NFC/NFD/通配符字面；
CURRENT 移动/live dirty 不影响固定代；真实 scan/output/shallow/组合 cap 与
合法空 entries；shallow-only/缺 recorded/祖先 commit/tree 对象/not-tree 普通
文件/symlink/gitlink/dirty/unknown/legacy/partial/promisor/root fallback/错
root；严格 query/HEAD 405+Allow GET 经 `GIT_TRACE` 证明零 Git 命令，合法请求
只出现只读 plumbing；CURRENT/主 SQLite/仓库/branch ref 指纹不变；payload
双负控/协调 mutation/oracle-only 替换/合法正控（含 no-oracle 四类负控：
recorded 非首行/全扫描首行非 recorded/纯空白 snapshot_id/混合 40-64 OID 长度，
以及真实 D gap recorded 缺席 complete 正控）；真实 opaque metadata/i64
边界/SHA-256（SHA-256 原始 capture 会误报 dirty，测试显式做 test-only manifest
归一化后验证 64-hex HTTP；不宣称 SHA-256 capture 端到端已验））。`output_bytes` 独立定义为各 entry 按 Rust `FileHistoryEntry`
声明顺序 compact JSON UTF-8 字节长度之和，而非 HTTP body 或原始 Git stdout 长度。

**错误映射**（按类型/变体分流，均不返回 200 空或伪造结果）：

- `400 bad_request`：缺/空 `snapshot_id`、缺/空/非法 `path`（`InvalidPath`）、
  非严格/越界预算、未知/重复/畸形 query（含 key/value percent/UTF-8 错误）。
- `404 not_found`：`DirectoryUnavailable`（目录在锚定 commit 缺失或不是 tree）。
- `409 snapshot_mismatch`：`snapshot_id` 不是当前已加载 snapshot（旧/错 pin）。
- `409 snapshot_revision_unavailable`：dirty/unknown/legacy/非 Git manifest，
  或 recorded commit 非法（`SnapshotRevisionUnavailable`/`InvalidCommitId`）。
- `409 history_repository_unavailable`：未配置授权 root 或授权 root 不是单一
  Git worktree top-level（`NotGitRepository`）。
- `409 history_repository_unsupported`：partial/promisor clone
  （`UnsupportedRepository`）。
- `409 history_object_missing`：recorded/祖先 commit 或 tree/对象缺失/不可读
  （`CommitUnavailable`/`MissingObject`，包括缺失 direct tree OID）。
- `500 history_git_unsupported`：Git <2.45 或版本无法解析。
- `500 internal`：内层不变量/解析错误（如 tree 类型不匹配、`MalformedCommit`、
  `GitCommand` 失败）；绝不转 200 空。

**capabilities**：`endpoints` 包含 `/api/v1/directory/history`；
`features.directory_history=true`（独立于 #70/#84）；`limits` 增加
`directory_history_commit_scan_default=256`、
`directory_history_commit_scan_max=4096`、
`directory_history_output_bytes_default=262144`、
`directory_history_output_bytes_max=1048576`；既有 `history_*`、
`file_history`、`file_history_pages` 与其它字段保持不变。

**Web 目录历史面板（#94，`web/src/main.ts` / `index.html` / `style.css`）**：
仅非根目录浏览视图在 `capabilities.features.directory_history === true` 时显示
显式 `Directory history` 入口（根目录/能力缺失不渲染入口）；打开
目录、刷新、聚焦、只浏览或分页滚动均不自动读取，只有显式点击才发一次请求。
点击时捕获当前已呈现目录的路径身份与固定 `snapshot`：目录身份与后端目录树
口径一致，仅 `trim_matches('/')` 去掉首尾所有 `/`（`/` 与 `//src//` 分别归一为
根目录与 `src`；首尾空格是路径字节不 trim，不做额外 URL 解码或改写），派生值
同时用于入口是否渲染（派生为空 = 根目录 = 无入口零请求）、请求 `path` 参数与
响应 `res.path` 校验，地址栏原始 `dir` 拼写保持不变。请求恰为
`GET /api/v1/directory/history?snapshot_id=<pin>&path=<literal>`（`encodeURIComponent`
一次编码，中文/空格/字面 `%` 保持字面），不发送预算/`limit`/cursor/
`next_page_token`/`repo`/`root`/`commit`，使用服务端 #92 默认预算；响应校验
`path`/`snapshot_id`（不符按 `snapshot_mismatch` 呈现，不重试/不回落 CURRENT）。
面板显示在右侧 xref 区域，目录列表留在 results，错误绝不清空目录行；按 API
顺序显示首父链 entries（复用提交 metadata）与锚定 `recorded_commit`，所有
提交标题/作者等以 `textContent` 普通文本呈现（`innerHTML` 为 0）；shallow、
scan、output 原因分别展示且可同时存在，空 partial 不显示完整空历史文案，
`has_next` 只作说明不提供 Load more/续页；`404 not_found`（目录缺失/非 tree）、
`409 history_object_missing`、`409 snapshot_mismatch`、`snapshot_revision_unavailable`
等错误显式带 `data-error-code`/`data-http-status` 且不重试。独立
`directoryHistoryToken` + 捕获 `viewEpoch`/`detailEpoch`/path/snapshot 在关闭、
切目录、打开文件、Back/Forward 后丢弃旧响应，不改 URL、不抢焦点；关闭后焦点
回入口且目录仍可浏览；不改变 URL/历史栈/目录分页与既有 #75/#85 文件历史。
测试：`web/tests/xref-nav.spec.ts` 7 项 hermetic（仅两参数/一次编码/普通文本/
顺序/关闭焦点；capability 缺失零请求；根目录 `/` 与 `dir=` 及只浏览零请求；
`/`、`/src`、`src/`、`//src//`、`//src/中文 空格%目录//` 等斜杠别名派生同一
规范 path/校验/请求且保持原 URL，`" src"`/`" src "` 不 trim 空格；shallow/scan/output/
组合/空 partial 分开且无 Load more；404/缺对象/响应错 pin/服务错 pin 错误且
保留目录行；延迟响应关闭/切目录/打开文件/Back-Forward 不覆盖/不改 URL/不抢
焦点）与 `web/tests/directory-history-real.e2e.ts` 4 项真实 Git + TCP
`xref serve` + Chromium（保留代 A/B 逐条对拍同 pin #93 JSON、中文/空格/字面
`%` 路径、后续 C/dirty 不混入；模拟 shallow/scan/output/组合/空 partial/错误 +
capability/root/只浏览零请求；延迟响应四类竞态；文件历史与目录列表分页冒烟）。
复现：`cd web && npm run test:ui`（154 项全过）与
`cd web && XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts directory-history-real.e2e.ts`。

**测试**：`crates/xref-server/tests/directory_history.rs` 4 项真实临时 Git +
HTTP router 用例（#174 新增 `directory_history_http_pin_compare_keeps_raw_pin_byte_literal`
覆盖原始字节 pin 比较/空白 400 与 404/409 顺序）：A/B/C 固定代（后续 C + dirty/untracked 不泄入）真实首父
merge/目录删除重建/中文空格 `%`/字面 `%25` 路径，响应与同代 #92
`directory_first_parent_history_for_snapshot` oracle 逐字段相等且与独立 Git
`rev-list --first-parent` + 目标 tree OID oracle commit 列表一致；scan/output/
组合预算逐项对拍 #92 partial；错 pin 409；错误/类型/根路径/缺失 tree/partial
marker/dirty manifest 404/400/409 正负对照；严格 query/预算重复/畸形/未知/
编码一次解码；HEAD 405+Allow GET 空 body 与零 Git 副作用（非 Git root HEAD
405 后 GET 409）；capabilities 新旧字段；#70 `file/history` 200 与 #84 pages
默认 409 回归。`crates/xref-server/src/lib.rs` 单测
`directory_history_error_mapping_splits_400_404_409_and_5xx` 覆盖
400/404/409/500 envelope。`crates/xref-cli/tests/directory_history_serve.rs`
2 项真实 `xref serve` 进程 + TCP：显式 `--snapshot B` 与 CURRENT C 两个真实
服务逐项对拍 #92 oracle、merge/删除重建、预算 partial、错 pin、参数拒绝、
HEAD 405+Allow GET 零副作用、dirty 不泄入、#70/#84 回归；shallow 仓库真实
TCP partial（含预算+shallow 原因并存）、缺目标 tree 409 `history_object_missing`
与有效 sibling 200 正对照、HEAD 405 零历史工作。复现：
`cargo test -p xref-server --test directory_history -- --nocapture`、
`cargo test -p xref-server --lib directory_history_error_mapping -- --nocapture`、
`cargo test -p xref-cli --test directory_history_serve -- --nocapture`。

#226 机器可验复现：`XREF_BIN=target/release/xref python3 tools/test_api_v1_schema.py
DirectoryHistoryContractHttpSchemaTest -v`（真实 Git+HTTP+raw Git oracle 与
schema/helper mutation 套件，不改生产 Rust/CLI/MCP/Web/索引）。

## 4.7 `GET /api/v1/directory/history/pages`

固定快照单目录 first-parent 历史的循环分页只读 HTTP 入口（#96），是 #95
`xref-index::history::{open_directory_history_session_for_snapshot,
DirectoryHistorySession}` 的薄 HTTP/会话适配层；不重做 Git 扫描/树比较/预算/
顺序语义，不改 §4.6 `/api/v1/directory/history`、§4.5
`/api/v1/file/history/pages`、§4.2 `/api/v1/file/history` 或其它 API；不做
Web、MCP、跨项目、客户端选择 repo/commit、旧版本跳转或 rename 跟随，不提供
持久化游标/URL/磁盘格式。

**启用与访问边界（仅 loopback）**：

- 默认禁用（`ServerOptions.directory_history_pages=false`，CLI 不传
  `--directory-history-pages`）：路由保持注册但返回
  `409 directory_history_pages_unavailable`，
  `capabilities.features.directory_history_pages=false`。
- CLI 仅通过显式 `xref serve --directory-history-pages` 启用，且 `serve()` 在
  打开索引 pool/router 之前校验 `--bind` 必须解析为 loopback IP
  （`IpAddr::is_loopback()`）；启用时绑定非 loopback 地址直接启动失败，不扩大
  既有访问边界。程序化嵌入可用
  `router_with_workers_and_directory_history_pages(..., Some(DirectoryHistoryPagesOptions))`
  显式构造等效 opt-in，或用
  `router_with_workers_and_paged_histories(..., file_history_pages,
  directory_history_pages)` 同时配置两条分页路由；调用方负责同样约束监听地址。
- 目录分页会话 store 与 #84 文件分页独立：容量、TTL、预算、随机密钥与 token
  前缀都分开，互不占名额、不能互用 token。
- `capabilities.limits` 如实报告生效的页大小/容量/TTL/session 预算值（默认：
  `directory_history_pages_page_size_default=20`、
  `directory_history_pages_page_size_max=100`、
  `directory_history_pages_max_active_sessions=32`、
  `directory_history_pages_idle_timeout_ms=300000`、
  `directory_history_pages_max_lifetime_ms=1800000`、
  `directory_history_pages_commit_scan_limit=256`、
  `directory_history_pages_output_bytes_limit=262144`）。这些是**服务端固定/
  构造选项**，HTTP 请求无法修改或扩大。
- **非空 `snapshot_id` 精确逐字节比较（#178 窄修）**：`open_directory_history_page`
  仅以 `trim().is_empty()` 判断空白必填并返回 `400 bad_request`，原始非空 pin
  不再 trim 地参与 `st.pool.snapshot_id() != snapshot_id` 精确比较；padded/
  wrong pin 在授权 root/Git/容量预留/session 创建前返回 typed
  `409 snapshot_mismatch` + re-pin hint，不 trim 成匹配、不 404、不消耗会话
  名额。#96 session 状态机与响应契约不变。

**两种请求形态与严格 query 白名单**：

1. **首次请求（无 `page_token`）**：必填 `snapshot_id`、`path`，可选
   `page_size`。`path` 为规范 repo 相对 literal 目录路径（非空、非根、
   `/` 分隔、无 `/` 开头结尾或空段/`.`/`..`/反斜杠/控制字符；中文/空格/字面
   `%` 由客户端 `encodeURIComponent` 编码一次）。`page_size` 必须是严格十进制
   整数且 `1..=100`（默认 20），`0`/超上限/非数字/`+1`/小数均
   `400 bad_request`，不静默 clamp。仅接受这三个参数；**不接受**
   `max_commits_scanned`/`max_output_bytes`（分页会话必须使用服务端固定
   #95 默认预算），`limit`/`repo`/`root`/`commit`/`revision`/`cursor` 等未知/
   预算参数（含 percent-encoded key）一律 `400 bad_request`。缺/空
   `snapshot_id` 或 `path` 为 `400 bad_request`；`snapshot_id` 不匹配当前
   loaded snapshot（含旧 pin）为 `409 snapshot_mismatch`；非法路径为
   `400 bad_request`，在 recorded commit 缺失或不是 tree 为 `404 not_found`。
2. **续页请求**：query 只允许 `page_token` 一个不透明标识，必填非空。与
   `snapshot_id`/`path`/`page_size` 组合、其它未知参数、重复 key 均
   `400 bad_request`；token 语法/格式非法或空为 `400 invalid_page_token`。
   续页不可更改 page_size 或预算，也不重新打开会话或回落到当前 pin/默认路径。

所有请求的 **key 与 value 都严格做一次 percent-decode + UTF-8 校验**（沿用
#78/#81/#93 的 `percent_decode_query_component`）：畸形 `%`、非法 UTF-8、
重复 decoded key（含编码变体）一律 `400 bad_request`；校验只判定，不写回字段，
不二次解码。空 query、重复参数、未知参数不会像 §4.2 那样被忽略。

**HTTP 方法语义**：本路由只接受 `GET`；`HEAD` 被显式拒绝为
`405 Method Not Allowed` + `Allow: GET`，且**零副作用**——不会落到 axum 默认
HEAD→GET 自动回退去执行有状态 handler，也不打开会话、不预留容量名额、不推进
`next_seq`、不消费 token、不运行任何 Git 命令。首次与续页位置的 HEAD 都返回
同一 405 + `Allow: GET`，随后对同一位置 GET 仍成功且分页拼接不变。

**固定 pin、预算与只读**：

- 首次请求在已加载 generation 的 immutable manifest `source_revision`
  （clean/git/完整 commit）与规范 literal 目录路径上打开 #95
  `DirectoryHistorySession`；会话由 open 一次性绑定 canonical 绝对授权 repo
  根、固定 commit、path、tree cache 和预算。root 仍沿用 §4.6/#70 的固定授权
  root/loaded manifest root 规则，HTTP 无 `root`/`repo`/`commit` 参数；请求不会
  读 live HEAD、CURRENT 或工作树内容，发布新 generation、移动 CURRENT、推进
  HEAD 或弄脏工作树后，已加载 server 与已建立会话仍只返回原 pin 的结果。
- 会话累计预算固定为 #95 默认
  `DirectoryHistorySessionOptions { max_commits_scanned: 256, max_output_bytes:
  262144 }`（不在 query 暴露，不能扩大）；服务端可将生效上限配置为更严格值并
  反映在 capabilities（默认值即为生产值）。会话 page_size 在首次请求确定后
  全程固定；小页不能绕过或重置累计 scan/output 预算。
- 响应 `200` **原样透出** #95 语义，不压平/改名/重排：`snapshot_id`、
  `recorded_commit`、`path`、`page_size`、`max_commits_scanned`、
  `max_output_bytes`、`entries[]`（字段与 §4.2 `FileHistoryEntry` 相同，不含
  diff/内部 file_id/work 计数）、`commits_scanned`、`output_bytes`、`has_next`、
  `range_exhausted`、`complete`、`truncated`、`shallow`、
  `renames_followed=false`、`rename_boundary_note`、`incomplete_reasons[]`
  （顺序固定 `commit_scan_limit_reached`/`output_byte_limit_reached`/
  `shallow_repository`，可并存）以及 `next_page_token`（`has_next=true` 时为下一
  位置的不透明 token 字符串；终态为 `null`）。
- `commits_scanned`/`output_bytes` 是 #95 的**会话累计 consumed** 语义：成功
  页上等于已交付累计值；输出上限页中已拒绝的 entry 不计 output_bytes，但扫描
  计数保留；`has_next=false` 不代表完整（`complete` 仍取决于
  `range_exhausted` 且 `incomplete_reasons` 为空）。scan cap、1 字节输出上限
  等 partial 均返回 `200` + `complete=false` + 原因，绝不是空成功；shallow
  页面 `truncated=false` 但 `complete=false`。稀疏窗口可出现 `has_next=true`
  但本页 `entries=[]` 的续页。会话结束时（`has_next=false`，无论完整/shallow/
  scan/output cap）返回 `next_page_token: null` 并立即清理服务端会话。

**不透明标识与会话语义**：

- `next_page_token` 格式为 `dhp1:{session_id}:{seq}:{mac}`：进程内随机 128-bit
  session id + 位置序号 + 以进程随机 256-bit 密钥计算的 blake3 keyed MAC；
  MAC 域分离并绑定**类型（目录分页）+ session id + 位置序号 + `snapshot_id` +
  `path`**。文件分页使用独立 `fhp1:` 前缀和独立 MAC 域/密钥。客户端不可猜测、
  不可伪造、不可构造跨 pin/跨路径访问；服务端仅在内存保存会话（无持久化、
  无磁盘/URL cursor、不写索引）；token 不含本地 repo root/凭据，也不序列化
  `DirectoryHistorySession`。
- **跨类型拒绝**：把文件分页 token（`fhp1:`）用于本目录路由返回
  `409 directory_history_page_mismatch`；把目录分页 token（`dhp1:`）用于文件
  路由返回 `409 file_history_page_mismatch`；均不消费页、不改变 token 所属
  会话。#84 对合法 `fhp1:` token 的既有行为不变，仅新增该跨类型显式拒绝。
- 续页时服务端校验 token 语法、session 存在、loaded snapshot 与 session 绑定
  snapshot 相同、MAC 与 session 绑定的类型/snapshot/path/position 一致、位置
  序号等于当前待消费位置；任一绑定不匹配/被篡改返回
  `409 directory_history_page_mismatch`（`seq` 超出当前待消费位置同样
  mismatch），不重开会话、不消费页、不回落到其它 pin/path。
- **会话级单次消费与并发**：每会话有一把进程内互斥锁，只在该会话的
  `next_page` Git 工作期间持有；全局 session map 锁只在查找/插入/删除/清理
  短临界区持有，Git 工作不占全局锁。每个 token 仅对应一个页位置；同位置重复/
  并发请求**至多一个**成功返回该页（`200` + 新 `next_page_token`），其它同位置
  请求不会消费下一页，明确拒绝为 `409 directory_history_page_conflict`。若获胜
  请求消费的是终态页（已清理会话）或过期/被清理，则旧 token 返回
  `410 directory_history_page_unavailable`。所有请求仍经既有 `run()` admission
  + `spawn_blocking`。
- **结束/失败/过期/重启清理**：终态页、#95 页中 Git/对象失败（如缺 tree/对象）
  都会立即从 map 删除会话；失败请求将 #95 typed `DirectoryHistoryError` 映射为
  对应 HTTP 错误（如 `409 history_object_missing`），**不返回空成功页或
  `complete=true`**；之后重放该 token 返回 `410 directory_history_page_unavailable`
  （即使缺对象已恢复，旧会话也不复用；需重新发起首次请求创建新会话）。服务
  重启后所有旧 token 因随机 session map/密钥失效，统一返回
  `410 directory_history_page_unavailable`（明确 typed 不可用，不回落/不重开）。

**容量、空闲过期与最长存活**：

- 活跃会话数上限默认 32（含进行中的首次请求预留名额；初始并发也不会超限）。
  满容量时新的首次请求立即返回确定性的
  `429 directory_history_pages_capacity_reached`（`retryable=false`，不执行 Git、
  不返回随机失败/部分页）；已有会话续页与完成/过期/失败释放名额后恢复。
- 每会话有 `idle_timeout_ms`（默认 300000ms，上次成功返回页后计时）与
  `max_lifetime_ms`（默认 1800000ms，自创建起绝对上限，续页不延长）。每个
  请求进入 store 时惰性清理满足 `now - last_used >= idle` 或
  `now - created >= max_lifetime` 的会话；过期 token 返回
  `410 directory_history_page_unavailable` 并释放容量。续页在取得会话锁之后
  重新取时判过期，并在非终页成功后用**完成时刻**刷新 `last_used_ms`；Git/处理
  耗时不会被算成客户端下一次空闲等待，`created_ms` 与最长寿命仍按创建计算
  （与 #84 文件分页同步修正，空闲语义一致）。时钟/短 TTL/容量可通过
  `DirectoryHistoryPagesOptions` 注入（测试用假时钟确定性推进，无 sleep 竞态）。

**错误映射**（按变体分流，不统一 400；均不返回 200 空或伪造结果）：

- `400 bad_request`：缺/空必填参数、非法 `page_size`、未知/重复/预算/root/
  commit/revision 参数、畸形 percent/UTF-8、续页附带额外参数、非法 `path`
  （`DirectoryHistoryError::History(InvalidPath/InvalidLimit)` 等）。
- `400 invalid_page_token`：续页 token 语法/格式非法或空。
- `404 not_found`：`DirectoryUnavailable`（目录在 recorded commit 缺失或不是
  tree，锚点 open 即拒绝）。
- `409 snapshot_mismatch`：首次 `snapshot_id` 不匹配 loaded snapshot（旧/错
  pin；不打开别的代、不回落 CURRENT）。
- `409 directory_history_pages_unavailable`：本进程未显式启用该路由。
- `409 directory_history_page_mismatch`：token 绑定类型/snapshot/path/position
  被篡改或不匹配，或跨类型 token 被用于本路由（不重开/不回落/不消费页）。
- `409 directory_history_page_conflict`：同位置 token 已被消费/并发重复请求
  失败（不消费后续页；终态已清理则可能为 410）。
- `410 directory_history_page_unavailable`：token 未知、已过期、已过最长存活、
  已终态/失败清理、被容量清理或服务重启后不可用。
- `429 directory_history_pages_capacity_reached`：活跃会话达到上限（确定性拒绝）。
- `503 busy`：既有 admission queue timeout（`retryable=true`，带
  `Retry-After: 1`；不隐式重试）。
- 既有映射：`409 snapshot_revision_unavailable`（dirty/unknown/legacy/非 Git
  快照或 recorded commit 非法）、`409 history_repository_unavailable`（未配置
  root 或非 Git/非单一 top-level）、`409 history_repository_unsupported`
  （partial/promisor 等）、`409 history_object_missing`（缺 commit/祖先 tree/
  目标 tree/object，含分页中途 parent tree 缺失）、
  `500 history_git_unsupported`（Git <2.45 或版本不可解析）、`500 internal`
  （内层不变量/MalformedCommit/Git 命令失败/会话锁异常）。
- 错误响应沿用共享 `{error,code,retryable}` envelope（`retryable` 仅 503
  `busy` 为 true）；`docs/api/schemas/error.schema.json` enum 已加入上述新
  code。审计覆盖：不新增/改变 #93 one-shot、#84 合法 token 续页响应与工具协议。

**机器可验证契约（#180）**：与 §4.5 文件路由共享同一套
`docs/api/schemas/history-pages-response.schema.json`（闭集 18 字段）+
`history-pages-entry.schema.json`（闭集 7 字段）+ structured query oneOf
`history-pages-query.schema.json`；OpenAPI 中两条路由各自固定目录
`rename_boundary_note`、route 错误 code/retryable 和 HEAD `405`/`Allow: GET`
非 JSON 空体零副作用，同时保留目录 first-parent 语义与目录 rename 说明，
不混入文件路径或 first-parent 语义。HTTP 实测查询编码/`page_size` 数字规则/
`page_token` 空、纯空白、percent、二次编码、混合形状及无独立 4096 字节
token 规则与 §4.5 相同；详见 `docs/api/schema-contract.md`
§Fixed-snapshot paged history contract。真实 HTTP schema 测试在
`tools/test_api_v1_schema.py`（production defaults）；受控低 cap/短 TTL/假时钟
router 用例仍由下列 #96 Rust 测试覆盖。

**测试**：

- `crates/xref-server/tests/directory_history_pages.rs` 11 项真实临时 Git +
  HTTP router/TCP 用例（#178 新增第 11 项 raw pin 精确比较/容量不消耗）：
  1. `directory_history_pages_disabled_opt_in_capabilities_and_strict_query_encoding`
     （默认禁用 409、capabilities feature/endpoint/limits、既有 #93 one-shot
     与 #84 默认禁用回归、首次/续页严格白名单与编码/重复/未知/预算/root/
     commit/revision 拒绝、错 pin/path、literal `%`/中文/空格路径、token
     篡改/未知/空/重复消费/终态清理与稀疏空终页）；
  2. `directory_history_pages_match_library_oracle_for_single_and_multi_pages_and_original_pin`
     （page_size 1/2/3/20/100 每页逐字段与 #95 固定 SHA library page 对拍、页
     拼接 entries 等于一次性 oracle、首屏后发布新 generation/移动 CURRENT/推进
     HEAD/改脏工作树仍只读原 pin、repo 不被读取修改）；
  3. `directory_history_pages_scan_and_output_budgets_are_cumulative_and_terminal`
     （scan cap 分页：页1正常、页2 bounded 末尾显式 partial/无 token/清理；
     output cap 1 字节空 partial 非 complete；scan+output 组合原因顺序并存；
     均与 #95 library 对拍）；
  4. `directory_history_pages_shallow_missing_tree_and_missing_parent_are_explicit_and_cleaned`
     （真实 `.git/shallow` 每页 shallow partial 且非 truncated/非 complete、
     终态空页；open 缺目标 tree typed 409 且释放 max_active=1 预留名额；
     分页中缺 parent tree → 409 history_object_missing、会话清理、对象恢复后
     重放仍 410，新请求恢复完整）；
  5. `directory_history_pages_expiry_capacity_and_terminal_cleanup_use_injected_clock`
     （假时钟验证 max_active=2 满容量重复 429、同位置旧 token 409、idle 到期
     410 释放容量、max lifetime 到期 410（含 idle 未到场景）、终态清理释放
     max_active=1 名额）；
  6. `directory_history_pages_concurrent_duplicate_token_yields_one_page_and_one_conflict`
     （同 token 并发续页恰一个 200 + 一个 409 conflict；获胜新 token 继续取完
     余页，拼接 entries 无重无漏等于固定 SHA oracle）；
  7. `directory_history_pages_head_is_405_allow_get_without_side_effects_over_real_tcp`
     （真实 loopback TCP + max_active_sessions=1：首次 HEAD 405 + `Allow: GET`
     且零 body，随后 GET 仍 200（若 HEAD 执过 GET handler 会 429）；容量被
     占用时 HEAD 首次仍 405 而非 429；续页位置 HEAD 405 + Allow GET 后同 token
     GET 仍返回第 2 页，继续到终态拼接 entries 等于固定 SHA oracle）；
  8. `directory_history_pages_cross_type_tokens_are_rejected_both_ways_without_consuming`
     （同时启用 #84/#96：文件 token 用于目录路由 409
     directory_history_page_mismatch 且原文件 token 仍可用、目录 token 用于
     文件路由 409 file_history_page_mismatch 且原目录 token 仍可用）；
  9. `directory_history_pages_dirty_partial_and_non_git_map_to_distinct_errors`
     （dirty 快照 409 snapshot_revision_unavailable、partial marker 409
     history_repository_unsupported、非 Git root 409 history_repository_unavailable；
     HEAD 405 与非法 page_size 400 先于历史工作）；
  10. `directory_history_pages_idle_deadline_uses_completion_time_not_request_start`
      （脚本注入时钟：第 2 页 t=1020 开始、t=1120 完成跨过 100ms 旧空闲窗口，
      完成时刻刷新 `last_used_ms`，紧接 t=1130 第 3 页仍成功；旧实现按开始时刻
      刷新会误 410；真实 idle/max-lifetime 过期由第 5 项覆盖）；
  11. `directory_history_pages_pin_compare_keeps_raw_pin_byte_literal_and_priority`
      （#178 窄修：仅 `trim().is_empty()` 判空白 400，原始非空 pin 精确比较先于
      授权 root/Git/容量/会话；padded/wrong pin 对存在与缺失目录均 409
      `snapshot_mismatch`、零 Git 访问且不消耗 max_active_sessions=1 容量；
      正确 pin 才进入 root 验证/占满唯一会话槽）。
  复现：`cargo test -p xref-server --test directory_history_pages -- --nocapture`。
- `crates/xref-cli/tests/directory_history_pages_serve.rs` 4 项真实 TCP `xref serve`
  进程用例：
  1. `cli_serve_directory_history_pages_requires_loopback_and_explicit_opt_in`
     （`--directory-history-pages --bind 0.0.0.0` 启动失败含 loopback 原因；
     默认禁用 route 409 + capabilities false + #93 one-shot 200 + #84 默认 409；
     显式启用 loopback 后 capabilities true/limits、literal `%`+中文+空格路径
     page_size=100 逐字段对拍 #95 complete）；
  2. `cli_serve_directory_history_pages_head_is_405_allow_get_without_consuming_page`
     （真实 TCP `xref serve`：首次 HEAD 405 + Allow GET 后 GET 首屏仍正常；对
     活跃续页位置 HEAD 405 + Allow GET 后，原 token GET 仍返回第 2 页，后续到
     终态逐页对拍 #95 固定 SHA library page 且拼接 entries 等于 oracle）；
  3. `cli_serve_directory_history_pages_real_tcp_matches_oracle_trace_current_move_and_restart`
     （真实 serve + 真实 Git：HEAD/非法参数/错 pin 前 `GIT_TRACE` 无历史 Git
     工作；保留 `--snapshot B` 下 page_size=1 逐字段对拍 #95，首屏后发布新
     generation/移动 CURRENT/推进 HEAD/改脏工作树仍只读 B；多页 page_size=2
     对拍；`GIT_TRACE` 证明整会话仅一次 `rev-list --first-parent --max-count=257`、
     每 commit ls-tree ≤1、仅命中读 `cat-file commit`、无 fetch/HEAD/
     diff-tree/diff/blame/blob/checkout/status；#93 one-shot 旧 pin 200、错 pin
     409；停止并重启 server 后旧活跃 token 410、新 pin 会话逐字段对拍 #95；
     repo/worktree 字节不变）；
  4. `cli_serve_directory_history_pages_shallow_missing_tree_and_cross_type_tokens_real_tcp`
     （同时 `--file-history-pages --directory-history-pages` 真实 TCP 双向跨类型
     token 409 且原 token 仍可用；真实 shallow 仓库逐页对拍 #95 且每页显式
     shallow partial/非 complete；真实 TCP 分页中删 parent tree → 409
     history_object_missing 无空成功、恢复并重放 token 仍 410、新请求完整）。
  复现：`cargo test -p xref-cli --test directory_history_pages_serve -- --nocapture`。
- 既有回归：`cargo test -p xref-index --test git_directory_history_paged` /
  `git_directory_history_paged_trace`（#95 库语义不变）、
  `cargo test -p xref-server --test directory_history -- --nocapture`（#93）、
  `cargo test -p xref-server --test file_history_pages -- --nocapture`（#84）、
  `cargo test -p xref-cli --test directory_history_serve -- --nocapture`（#93）、
  `cargo test -p xref-cli --test file_history_pages_serve -- --nocapture`（#84）。

**Web 目录历史面板手动续页（#101，`web/src/main.ts` / `style.css`）**：
纯前端消费者，不改服务端/CLI/API/Git、#85 文件历史、目录树分页、diff 或
blame；不做旧提交跳转、rename 追踪、自动预取或滚动加载。
- **门禁与首屏**：仅 `capabilities.features.directory_history_pages === true`
  且 #94 的非根目录 `Directory history` 入口可用（`features.directory_history
  === true`、`directoryHistoryPath()` 归一化后非空）时走 #96
  `/api/v1/directory/history/pages`；根目录保持 #94 无入口/零请求。首屏只发
  `snapshot_id`（固定渲染 pin）+ 归一化的目录 literal `path`（仅 trim 首尾
  `/`，保留空格/中文/字面 `%`，一次 `encodeURIComponent`；URL 原始 `dir`
  拼写不变；不带 `page_size`/其它参数），不回落旧 `/directory/history` 或
  CURRENT。未启用 `directory_history_pages`（缺 feature、能力查询 404/失败）
  时保留 #94 单次历史原行为、原警示（`has_next` 提示无分页）且无 Load more；
  已启用但分页首屏报错（含 409/错 pin/500）只用 `.directory-history-error`
  显示，不回退旧入口/CURRENT。
- **手动续页**：`has_next=true` 时显示 `.directory-history-more`（`Load more`）
  与 `.directory-history-more-status`；点击只发
  `GET /api/v1/directory/history/pages?page_token=<opaque>` 一个参数（
  `requireSnapshot:false`，不带 `snapshot_id`/`path`/`page_size`/预算/cursor），
  沿用会话默认 page_size；`next_page_token` 只保存在当前面板 session 内存，
  不进 URL/history/DOM/可见文本。原序追加 `.directory-history-entry`，不清旧行、
  不本地重排/去重；`aria-disabled`+`aria-busy` 保持按钮可聚焦，in-flight
  guard 忽略重复点击/Enter，成功后换新 token。DOM `.directory-history-body`
  带 `data-snapshot-id`/`data-path`/`data-recorded-commit`/`data-complete`/
  `data-truncated`/`data-shallow`/`data-has-next`/`data-range-exhausted`/
  `data-renames-followed`/`data-pages-loaded`/`data-page-size`/
  `data-incomplete-reasons`，`.directory-history-range` 显示
  `Entries N (P pages) ... page size ...`。
- **末页/部分/错误与显式重读**：按 `has_next`/`complete`/`incomplete_reasons`
  区分：`has_next=true` 显示更多状态/按钮；`has_next=false` 且 `complete=true`
  隐藏按钮并显示 `.directory-history-complete`（穷尽）；被 scan/output/shallow
  截断显示 `.directory-history-partial`（原因分离/并存）及
  `.directory-history-terminal-partial`，不显示 complete；空页显示
  `.directory-history-page-empty`（总条目为 0 时再按 complete 区分
  `.directory-history-empty` 与 `.directory-history-empty-partial`）。Load more
  失败（409/410/500/网络/响应错 pin）保留已有行、显示
  `.directory-history-page-error`（`data-error-code`/`data-http-status`，
  `role=alert`）与 `.directory-history-reload`（`Reload directory history`），
  不自动重试、不复用旧 token、不从头读、不回落旧入口/CURRENT；按钮持焦时焦点
  交给 reload（否则不抢焦点）。点击 reload 显式发起新的首屏请求（仍用固定原
  `snapshot_id` + 规范 path；不消费旧 token），成功前保留旧行与面板，成功
  后原子替换为新首屏；同一面板 reload/入口重复触发在 restarting/inFlight 期间
  被忽略，失败保留旧行并再次显示 reload。末页/重启成功仅当 `Load more`/面板
  操作区持有焦点时把焦点交给 `.directory-history-status`/新按钮，用户已移走
  的焦点不抢。
- **空闲面板复用与首屏失败重试（#101 P2 返工）**：同目录、同 pin、同
  `viewEpoch`/`detailEpoch`、同面板 `token` 且当前分页 session 已成功加载首屏
  （`pagesLoaded > 0`、`bodyEl` 仍连接、session 仍 current 且非
  inFlight/restarting）时，重复激活目录栏 `Directory history` 入口直接复用
  现有面板：保留已加载条目、进度文本、分页 session/token，不发新请求、不
  `replaceChildren`、不重置续页位置；仅当激活来自该入口或中性
  `<body>`/`documentElement` 时把已设 `tabIndex=-1` 的面板聚焦（`.directory-history-panel:focus`
  有可见 outline），若用户焦点已移到其它元素则不抢焦点。关闭后重开、显式
  `Reload`、切换目录/pin 或 `viewEpoch`/`detailEpoch` 变化仍启动新面板/新
  session（现有身份检查不放宽）。仅从未成功加载首屏的分页失败面板追加
  `.directory-history-retry`（`Retry directory history`）显式重试入口，点击后
  以固定原 `snapshot_id` + 规范 path 走新 session；不自动重试、不回落 #94
  one-shot/CURRENT，续页失败仍只有既有 `.directory-history-reload`，不改
  #94 单次历史行为。
- **失效/晚响应**：独立 `directoryHistoryPageToken` session identity + 面板
  token + 捕获 `viewEpoch`/`detailEpoch`/`currentPath`/`snapshotId`/规范 path；
  关闭/重开、切目录/文件、Back/Forward、切代/错 pin 均使旧响应无效，不能复活
  面板或追加到新列表。关闭恢复入口焦点；面板操作/错误/续页均不改 URL/history
  或目录列表行。
- **测试**：`web/tests/xref-nav.spec.ts` 新增 11 项 hermetic：`directory
  history pages use strict #96 query shapes, append in order, and ignore
  duplicate clicks`（严格两参数首屏/单 `page_token` 续页/三页追加/同步重复
  点击/末页 complete/焦点/token 不泄露）；`directory history pages
  capability-off keeps #94 one-shot behavior and root stays zero-request`；
  `directory history pages normalize literal directory aliases and keep root
  zero-request`；`directory history pages distinguish exhausted complete,
  partial caps/shallow and sparse empty pages`；`directory history pages
  keyboard Enter keeps focus on Load more, terminal status and does not steal
  moved focus`；`directory history pages preserve rows on errors and reload
  explicitly without concurrent old-token restart`；`directory history pages
  keep rows on expired token and wrong-pin responses and first-page errors
  never fall back to one-shot`；`directory history pages close and reopen uses
  a new session and drops old delayed continuation`；`directory history pages
  drop late responses after close, directory switch, file open and
  Back/Forward`；`directory history pages require both pages capability and
  the directory history entry`；#101 P2 返工新增 `directory history pages
  reuse an idle loaded panel without new requests and first-page failure retry
  starts a fresh session`（首屏 500 仅显式 `.directory-history-retry` 无自动
  重试/回落，点击重试后新 session 成功；加载两页保持可续后重复鼠标/键盘
  激活条目/进度/请求数不变且面板聚焦，焦点移到 Close 时不抢；原 Load more
  仍用原 token 续第三页；关闭重开仍为新 session 首屏请求）。全套
  `npm run test:ui` **206 passed**。
  新增真实 `web/tests/directory-history-pages-real.e2e.ts` 2 项（真实 Git
  双代 + 实际 TCP `xref serve --directory-history-pages` loopback + Chromium）：
  `directory history pages match #96 baseline across three pages for literal
  alias paths and preserve duplicate/Enter/focus semantics`（48 commits fixture，
  目标目录 45 条 first-parent commit 默认 page_size=20 分 20+20+5 三页逐项#96
  对拍；`//TARGET//` 别名 URL 保持而请求 path 规范；同步重复点击只发一次；
  keyboard Enter 到末页焦点交状态区；token 不进 DOM/URL/history；根目录零入口
  零请求）与 `two generations keep pages pins isolated, unavailable old pins
  stay zero-request and disabled pages keep #94 one-shot history`（genA/genB
  固定 pin 分页首屏各代对拍，serverB 上旧 pin genA 深链接不可用且零 pages/
  legacy 请求；无 `--directory-history-pages` 的真实 server 仍 #94 单次历史，
  capability 为 false、无 Load more）。real e2e 回归 16 项通过（新 directory
  history pages 2 + 原 directory-history-real 4 + file-history-pages-real 4 +
  file-basename-real 6）；#101 P2 返工复跑 `npm run test:ui` **206 passed**，
  `directory-history-pages-real.e2e.ts` 2 + `directory-history-real.e2e.ts` 4
  = **6 passed**，`npm run test:build-base` 通过。复现：
  `cd web && npm run test:ui` 与
  `cd web && XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts directory-history-pages-real.e2e.ts directory-history-real.e2e.ts file-history-pages-real.e2e.ts file-basename-real.e2e.ts`。

## 4.8 `GET /api/v1/file/mount-history`（#262/#266，显式 opt-in：嵌入方或 CLI serve）

独立的固定快照、固定多仓、单授权 mount 文件近期历史只读 HTTP 薄接口
（`/api/v1/file/mount-history`），桥接 #261
`xref_index::history::recent_mount_file_history_for_snapshot`。它不是 §4.2
`GET /api/v1/file/history` 的替代或扩展：既有 #70 路由、响应 15 字段、
默认单根 `serve()`、retained HTTP、普通单仓 Web history、MCP、索引格式和默认
capabilities 全部保持不变。显式 opt-in 路由注册时仅新增最小 capability
发现（见下）；#279 提供独立 Web `Mount history` 只读入口消费本路由，不改变
普通 `File history`。#266 为单授权 mount 增加 CLI 本地显式授权入口
（复用同一路由/核心 `router_with_workers_settings_with_mount_history`），
#268 进一步以 Linux/WSL 真实官方 git-repo v2.75 最小本地 fixture 验证默认
Repo split layout（`.repo/projects` gitdir + `.repo/project-objects` 对象库 +
mount `.git` symlink）下固定捕获/单授权 mount 历史正例与 fail-closed 负控；
不做 Web/MCP/分页、多仓全树、生产热切、自动 GC 或 AOSP 全树/Soong/部署/
Repo `--worktree` 模式支持（Git `git worktree add` linked worktree 已由 #271
验证，见下）。

**启用与固定身份**：路由默认**未注册**（无 mapping 时没有
`static_dir` 对 `/api/v1/file/mount-history` 返回 axum 默认 404，配置了含
`index.html` 的 `static_dir` 时沿用既有 SPA static fallback 返回 200 HTML 而非
mount-history JSON；两种默认配置都不注册/启用本路由，均不返回 history 数据，
非 typed 409）。存在两种显式启用方式，最终都走同一 #262 路由/核心及 fixed
`SearcherPool` 架构：

- **嵌入方程序化 opt-in**：显式调用
  `router_with_workers_and_mount_file_history(pool, ..., authorized_mount_roots)`，
  传入已加载的固定快照 `SearcherPool`（immutable snapshot identity；不按请求
  读取 `CURRENT`/manifest/live HEAD/cwd）及调用者授权的完整
  `AuthorizedMountRoot { mount, repo_root }` 列表。
- **CLI/`serve()` 显式本地 opt-in（#266）**：`xref serve` 使用可重复参数
  `--mount-history-root <MOUNT>=<ABSOLUTE_LOCAL_ROOT>`（对应
  `ServerOptions.mount_history_roots`）。仅在显式传入至少一个 mapping 时启用；
  不传或空列表保持路由未注册及默认 404/static fallback 行为。每个值只按
  **第一个 `=`** 分隔为 mount key 和本地 root，保留合法绝对路径中后续的空格/
  Unicode/`=` 字节；mount key 必须是非空、规范化 workspace-relative mount
  identity（与 #261 同规则：无 `\`、前导 `/`、冒号、控制字符、`.`/`..`/空段，
  不是项目名），本地 root 必须非空且按当前平台路径语义为绝对路径（Windows
  drive/UNC 与 POSIX `/...`，不展开 `~`、不接收相对路径）。缺失 `=`、空
  mount/root、重复 mount、非法 mount key、相对 root 均在启动前失败退出（有界
  stderr 错误）；启用时要求 `--bind` 解析为 loopback IP，非 loopback 在打开任何
  index pool/router 之前拒绝（与 `--file-history-pages` 同策略），不扩大访问
  边界。启动时捕获当前服务的固定 snapshot（`CURRENT` 或显式 `--snapshot`，不
  按请求重读）与不可变授权列表；不读请求参数选择 root/repo/mount/project/
  commit/revision，也**绝不**由 `--root`、`CURRENT`、live HEAD、cwd 或 manifest
  声明的 revision/name 推导未映射路径的 root。错误/未授权/未映射 root 仍由
  #261 在 Git 前 fail closed（typed `409
  mount_file_authorization_unavailable`），配置的绝对路径/host root 永不出现在
  HTTP 响应、错误、capabilities 或 workspace 发现中。只读，不修改 index、repo
  或授权目录。CLI `serve()` 切到共享的
  `router_with_workers_settings_with_mount_history` 传递全部既有 CLI 选项
  （single-root #70、file/directory paging、explicit snapshot、file diff、
  search/context、static/CORS 等），不会因为新增 opt-in 悄悄丢失既有选项；
  与 `--h2c-search-cancel` 共用同一 router（该 transport 选项只改变搜索取消
  语义，不扩大本路由权限）。

构造/启动后固定 snapshot id 和授权列表在实例生命周期内不可被请求修改；生产
热切不支持，变更需重启。每个 HTTP 请求通过既有 `run()` admission/worker 池
取得与该固定快照绑定的只读 `Searcher` 连接；不启动 session、不发放 token；
仍走与 #70 相同的既有 `run()` 队列 timeout、worker 并发与离池后 execution
约束（不新增搜索 deadline/等待）。认证/授权失败、错误 root、同名 mount
映射冲突、缺失 mapping、相对/非规范化 mount key 均 fail closed（typed
`409 mount_file_authorization_unavailable`），任何 Git 子进程之前完成。

**请求（严格 once form/percent decode）**：只接受 query 参数
`snapshot_id`（必填）、`path`（必填）、`limit`、`max_commits_scanned`、
`max_output_bytes`；其它任何参数（包括 `repo`/`root`/`mount`/`project`/
`commit`/`revision`）或 duplicate 参数均 `400 bad_request`。key/value 只做
一次严格 UTF-8 percent/form 校验（不写回、不二次 decode）；`+` 按 form 解码
为空格，`%2B` 为字面 `+`，`%252B` 为字面 `%2B`。`path` 是完整 workspace-relative
literal path（`mount + "/" + repo-relative path`），不 trim、不做 Unicode
normalization、不 percent-decode：非空、`/` 分隔、无绝对路径/`..`/`.`/空段/
反斜杠/NUL/控制字符、<=4096 UTF-8 字节；Unicode/空格/`+`/字面 `%2B` 按字面
保留。`snapshot_id` 只以 Rust `trim().is_empty()` 判缺失/纯空白 `400
bad_request`；任何非空白 raw pin 按字节原样与固定 loaded snapshot 比较（不
trim），旧/错/前后空白包裹 pin 为 `409 snapshot_mismatch`，且先于 path/
预算/Git。`limit` 默认 20 上限 100、`max_commits_scanned` 默认 256 上限
4096、`max_output_bytes` 默认 262144 上限 1048576，严格 ASCII 十进制、
不静默 clamp；空/0/负/`+`/小数/非数字/溢出/超上限均 `400 bad_request`，
与 #70 预算规范一致。

**固定快照与授权校验（全部委托 #261 库函数，不复制 Git 算法）**：固定
snapshot 的 `workspace_repositories` 必须为合法 `repo_manifest_mounts`；mount
按精确 `/` 段边界唯一归属（相邻 mount 如 `a`/`a2` 不按字符串前缀误配；嵌套/
重叠 mount 拒绝）；选定 mount 必须具有捕获期 clean 完整 40/64 位 Git commit
provenance（dirty/unknown/declared-only/legacy/非 Git/partial capture 等
`409 mount_file_provenance_unavailable`，绝不返回空成功）；选定 mount 的捕获
manifest `project_name` 不得为绝对路径形态（POSIX 前导 `/`、Windows 盘符
前缀、UNC/前导 `\`，由 #261 共享验证在任何 Git 查询前拒绝为同一 typed
`409 mount_file_provenance_unavailable`，错误不回显该名称；普通相对项目名与
同名 mount 保留，邻 mount 正常相对名称不受影响）；`workspace_path`
必须由固定 snapshot 不可变 store 精确证明被捕获（有效归属但未捕获/二进制
跳过文件为 `404 mount_file_uncaptured`，无 mount 归属为 `404 not_found`）。
调用者授权 root 必须绝对路径且 canonicalize 等于固定快照记录的 `root +
mount` canonical 路径；缺 mapping/重复/别名/项目名 key/错 root/邻 mount
root 均 `409 mount_file_authorization_unavailable`；所有拒绝均在共享 #70
Git core 之前完成（零 Git 子进程）。不读取 `CURRENT`/live HEAD/工作树，
不自动 fetch/checkout/写对象库或索引；认证通过后直接调用共享
`recent_file_history`（#70 core），因此 partial/promisor、Git >=2.45、
`GIT_NO_LAZY_FETCH=1`、对象缺失、shallow、scan/output/limit partial、
rename 边界、merge/parents/coordinate 语义与 §4.2 完全一致。覆盖普通
standalone Git mount，并经 #268 Linux/WSL 真实官方 git-repo v2.75 默认 split
layout（`.repo/projects`/`.repo/project-objects`/mount `.git` symlink）最小
fixture 验证；授权 root 仍由固定快照 `root + mount` canonical 校验，Git 只读
该授权 checkout 自身解析的元数据/对象库，不搜索任意外部 Git 目录、不放宽
错 root/同 OID alternate checkout 拒绝。经 #271 真实 `git worktree add`
linked worktree（`.git` gitfile + primary `.git/worktrees/<name>` + 共享
common-dir/对象库）验证固定捕获、授权 linked root、旧 pin 实际 commit 绑定与
同 OID alternate root 拒绝（错误/无授权均在 Git 前 typed 409，零 Git trace）。
不声称 Windows/macOS 官方 Repo 布局、AOSP 全树/Soong/部署/Repo `--worktree`
模式或 Repo+shallow/promisor/缺对象组合（细节/限制见
`docs/repo-split-layout.md`、`docs/linked-worktree-capture.md`）。

**响应（200，闭集 18 字段）**：`snapshot_id`（固定加载 snapshot）、`mount`
（唯一捕获 workspace-relative mount identity）、`project_name`（捕获
manifest 项目名元数据，可同名；绝不返回绝对路径形态，否则已 fail closed）、
`recorded_commit`（选定 mount 实际 clean
commit OID）、`workspace_path`（literal 请求 workspace 相对路径）、
`repo_relative_path`（literal mount 相对路径）、`limit`、
`max_commits_scanned`、`max_output_bytes`、`entries[]`（与 #70 完全相同的
7 字段 `FileHistoryEntry`：commit/parents/author_name/author_email/
author_time/committer_time/subject）、`commits_scanned`、`output_bytes`、
`complete`、`truncated`、`shallow`、`renames_followed=false`、
`rename_boundary_note`（固定 `RENAME_BOUNDARY_NOTE`）、
`incomplete_reasons[]`（`limit_reached`、`commit_scan_limit_reached`、
`output_byte_limit_reached`、`shallow_repository`，语义/顺序/耦合与 #70
一致）。响应与错误绝不包含本地绝对 root、授权 root 路径或
`workspace_repositories` provenance 主机路径/完整 provenance 区块；JSON
Schema `docs/api/schemas/mount-history-response.schema.json` 为闭集契约。

**错误与方法**：GET 注册并显式 `HEAD` 返回 `405` + `Allow: GET` + 空 body
（不触碰 store/session/token/admission/Git）；其他非 GET 方法 `405`。
`400 bad_request` 覆盖严格 query/path/预算/缺失必填及内部非法 path/limit；
`404 not_found` 覆盖无捕获 mount 归属或 recorded commit 无 blob；
`404 mount_file_uncaptured` 覆盖未捕获路径；`409 snapshot_mismatch` 覆盖旧/
错/raw padded pin；`409 mount_file_history_unavailable` 为防御性 disabled
（默认 router 实际未注册路由）；`409 mount_file_provenance_unavailable` 覆盖
legacy/dirty/unknown/无效 workspace provenance、非 clean 选定 mount 或绝对
路径形态的选定 mount 项目名；
`409 mount_file_authorization_unavailable` 覆盖未授权/错误/相对/重复/项目名
mapping 与 root mismatch；`409 snapshot_revision_unavailable`、
`history_repository_unavailable`、`history_repository_unsupported`、
`history_object_missing` 与 §4.2 同名错误一致（分别覆盖非法 recorded commit、
非单 Git worktree top-level root、partial/promisor、缺 commit/tree/object）；
`500 history_git_unsupported` 覆盖 Git <2.45/无法解析版本，`500 internal`
为脱敏内部失败；`503 busy` 沿用队列 timeout（retryable=true + Retry-After）。
任何错误均不转换为空 200 历史。

**默认回归与发现（#279）**：默认 `GET /api/v1/file/history` 15 字段 shape、
status/pin/query/预算行为不变；默认/retained/无 opt-in 的
`/api/v1/capabilities` 仍为 37 个既有点、35 feature 与 76 limit，不含
`/api/v1/file/mount-history` 端点或 `mount_file_history` feature（不假装可用）。
当且仅当显式 opt-in 路由实际注册时（嵌入方 opt-in 构造或 CLI
`--mount-history-root` 非空映射），capabilities 仅新增
`features.mount_file_history=true` 与 `endpoints[]` 中的
`/api/v1/file/mount-history`（38 端点 / 36 feature，76 limit 不变，不新增
detail 对象/limit），两者由 schema 与独立 validator 强制成对；绝不暴露配置的
绝对 root、授权 mapping 或 repo object storage，默认 CLI serve 仍不启用本
路由。独立的 `mount_file_blame`（#283/#285）仅在其自身 embedding 构造器或
`--mount-blame-root` 非空映射实际注册时增加对应 feature/endpoint；与
`mount_file_history` 互不混用，两者同时启用为 39 端点 / 37 feature，limit
仍 76。普通 `file_history`/`file_history_pages` 字段语义和路由与
`mount_file_history` 明确独立。契约：
`docs/api/schemas/capabilities-response.schema.json`（闭合 schema + 可选
coupling）、`tools/test_api_v1_schema.py`（inventory/schema/semantic 与真实
TCP opt-in discovery/no-leak 检查）、OpenAPI 与
`docs/web-mount-file-history.md`。#279 Web `Mount history` 按钮在文件栏常驻
作为发现/解释未配置或不可用状态的 UI；面板仅在 capability 与固定快照
workspace catalog 完整 captured clean Git provenance（复用 #255
`verifiedCleanGitSourceRevision` 并要求扁平 status/revision/observed_head/
dirty/reason/files 与嵌套 source_revision/capture 一致）通过后发请求，响应
校验固定请求默认值、entry commit 唯一、精确 serde_json compact
`output_bytes`、reason 顺序/预算耦合、固定 rename note 与 signed i64 时间戳；
日期有效时 ISO、否则诚实显示原始 Unix seconds，不因超出 JS Date 范围误报
provenance 未确认。

**MCP sibling（#301，`openxref_mount_file_history`）**：`xref mcp` 新增第 27 个
只读本地工具，薄映射本路由；不改变 HTTP/库/索引/授权、旧 26 工具、context、
CLI/Web/retained router，不做分页/自动热切/部署/单仓 history fallback。严格闭集
schema：required 显式 raw 非空 `snapshot_id`、literal normalized workspace
`path`（`mount/repo-relative`；非空、<=4096 UTF-8 bytes、无控制/NUL/反斜杠/
绝对/穿越/`.`/`..`/空段）与 optional strict JSON integers `limit` 1..=100
default 20、`max_commits_scanned` 1..=4096 default 256、`max_output_bytes`
1..=1048576 default 262144（沿用上文 #262 明示范围/默认，不新增额外预算参数，
省略不发送、绝不 clamp）；`additionalProperties=false`；本地结构/硬边界不合法
typed 400 零 backend 请求，非空白 padded/wrong/CR/LF pin 与 path 原样一次编码
转发，合法调用恰一 GET，无 preflight/retry/fallback/分页/额外 Git 查询。200
响应对拍闭集 18 字段与 entry 7 字段并直接作为 `structuredContent`/`response`
（无 wrapper，text JSON 相等），Rust validator 按字段名双向闭集与上文全部可确定
身份/预算/entry/bytes/reasons/flags 语义 fail-closed 校验；partial/shallow/
空结果不压成 complete 空成功、不伪造条目；200 错 pin typed 409
`snapshot_mismatch` + re-pin hint，畸形内部矛盾 typed internal，后端 typed
400/404/409/500/503 原样透传带 `_meta.http_status`/retryability。Rust 与 Python
`check_mount_history_data_semantics` 共用
`tools/fixtures/mount-file-history-validator-parity.json`（10 正控/66 负控）；
真实临时多仓 Git/CLI serve/TCP/stdio/raw fixed Git history oracle 与受控 mock
分别在 `crates/xref-cli/tests/mcp_mount_file_history_serve.rs`；官方 SDK 1.27.0
真实调用/直连 HTTP/raw oracle 及相邻负控同步于 `tools/verify_mcp_sdk_interop.py`；
历史 report verifier 保留 #299/#300 的 26-tool 档位，当前 27-tool clean binary。

**测试**：`crates/xref-server/tests/file_mount_history.rs` 6 项真实临时
多仓 Git + 真实 TCP：两个同名项目相同 repo-relative path（含 Unicode/space/
`+`/literal `%2B`）、不同 commit 与同 OID 不同 checkout 两组、`a`/`a2`
相邻前缀 mount，逐项与 #261 库函数和独立 raw Git oracle 对拍；A/B 固定快照与
后续 C/dirty/live HEAD/CURRENT 隔离；未授权/缺失/错 root/相对/重复/项目名
mapping、邻 mount/前缀、未捕获/跳过文件、遍历/控制字符/字面双 decode、严格
query/重复/unknown/非法 percent/UTF-8/预算、HEAD 405、dirty/legacy/
declared-only unknown provenance；真实 shallow/scan/output cap/partial 与
#70 HTTP route 逐字段对拍及 partial/promisor/缺失对象错误对拍；真实 producer
生成 `project_name` 等于实际绝对 repo root 的负控（typed 409、零回显、邻正常
项目名正控 200）与 POSIX/Windows drive/UNC 形态单测；全部响应/错误无本地绝对
路径泄漏；repo/workspace/index 查询前后指纹不变且无 `index.lock`；默认单根
history/capabilities、无 `static_dir` 默认 404 与配置 `static_dir` 时既有
SPA fallback 200 HTML（非 history JSON）回归。
`crates/xref-server/tests/file_mount_history_trace.rs` 单进程 `GIT_TRACE`
证明无 `static_dir` 默认 disabled 404、HEAD/POST、strict query、旧/错/padded/blank pin、
邻 mount/前缀、未授权/错 root/相对/重复 mapping、未捕获、dirty/legacy/
unknown provenance 等全部负控在必要条件校验失败时**零 Git 子进程**，随后
同名两 mount 正控成功且 trace 恰有两次 `rev-list`、无 status/checkout/fetch/
remote helper/live HEAD 查询。`crates/xref-cli/tests/mount_history_serve.rs`
（#266）真实 `xref serve` process + public temp Git + 真实 TCP：无 mapping 默认
404/static HTML fallback、默认 capabilities 37/35/76 不变、显式 mapping 时
capabilities 仅新增 feature/endpoint（38/36，limit 76 不变且无 root 泄漏）、既有 single-root
#70 与 `--file-history-pages --directory-history-pages` 组合；重复/空/非法
mapping、相对 root、缺 `=`、非 loopback 在 pool 前启动失败（有界退出），
合法平台 Windows drive/UNC 与 POSIX 绝对根、含空格/Unicode/`=` 的 root 与
`MOUNT=ROOT` 首 `=` 解析；同名项目、邻 mount `a`/`a2`、同 OID 不同 checkout、
Unicode/空格/`+`/`%2B` 路径、显式 `--snapshot A` 与 CURRENT B 分别对拍 #261
库函数/原生 Git oracle/既有 #262 router 响应，后续 C/dirty/HEAD/CURRENT 隔离；
未授权/错 root/wrong pin/非法 query/HEAD/POST 等拒绝在正向查询前 `GIT_TRACE`
文件为空（零 Git），正向查询每请求恰一 `rev-list` 且无 status/checkout/fetch/
live HEAD；实际 workspace/index 逐文件指纹前后不变且无 `index.lock`；响应/
错误/capabilities/workspace 均不泄露配置绝对 root。`tools/test_api_v1_schema.py`
`MountHistorySchemaContractTest` 校验新闭集 schema/OpenAPI path 与默认
capabilities schema 不退化，并用独立 `check_mount_history_data_semantics`
checker 校验 mount 身份/路径段关系/literal path/expected context/非绝对
project_name 与 #70 字段投影（真实形态样本正控，身份/字节/绝对项目名变异
负控；明确 JSON Schema 本身不证明 cross-field semantics）。#279 另校验
capabilities schema/validator 的 optional `mount_file_history` feature +
endpoint 成对耦合，并在真实 TCP opt-in 服务器上验证 discovery 与无
root/mapping/object-storage 泄漏；Web hermetic 13 项
（`web/tests/web-mount-history.spec.ts`）与真实 Git/TCP/Chromium 6 项
（`web/tests/web-mount-history-real.e2e.ts`，含真实 clean provenance 正控与
`git hash-object` 构造 author_time=8640000000001 极端时间真实 TCP/Chromium
正控）见 `docs/web-mount-file-history.md`。复现：
`cargo test --locked -p xref-server --test file_mount_history -- --nocapture`、
`cargo test --locked -p xref-server --test file_mount_history_trace -- --nocapture`、
`cargo test --locked -p xref-cli --test mount_history_serve -- --nocapture`。
限制：固定快照单授权 mount 单文件近期历史，无分页/任意 revision 跳转/自动加载/
跨挂载 diff/blame/全树预索引/MCP/跨 repo 聚合历史/自动部署/full AOSP；Web
`Mount history` 只读近期历史（见 `docs/web-mount-file-history.md`），不把
未完结果当无历史、不静默 fallback 到普通单仓 history；授权 root 仅按固定快照
`root + mount` canonical 验证，迁移后的任意 alternate root 无法由 metadata
证明而 fail closed；嵌套/重叠 mount、跨项目 move/copy、全树历史与 rename
follow 不支持。本票不访问
私有 Android checkout；#268 已在 Linux/WSL 以真实官方 git-repo v2.75
`repo init/sync` 最小本地 fixture 验证默认 `.repo/projects` +
`.repo/project-objects` split layout（含同 project 复用 object store、A/B/C
固定快照、独立 Git oracle、只读指纹与 GIT_TRACE 零 Git 负控），另以真实
`git init --separate-git-dir` 跨平台控制验证元数据在 mount 外仍遵守固定捕获/
授权 root；#271 另在 Windows 原生与 WSL/Linux 以真实 `git worktree add`
linked worktree 双 mount/standalone root/普通无 Git 邻接目录验证固定 A/B/C
pin、invalid/missing gitdir 诚实 unknown、旧 pin history 与同 OID 错 root 拒绝；
该 separate-git-dir 控制与 linked-worktree 验证不作为 AOSP 支持声明，
Windows/macOS 官方 Repo 布局、AOSP 全树/Soong/部署/Repo `--worktree` 模式及
Repo+shallow/promisor/缺对象组合仍未覆盖；macOS 原生 linked-worktree 未本地
运行（常规 CI 覆盖）。完整限制见 `docs/repo-split-layout.md` 与
`docs/linked-worktree-capture.md`。

## 4.9 `GET /api/v1/file/mount-blame`（#283/#285，显式 embedding 或 local loopback-only CLI opt-in）

`GET /api/v1/file/mount-blame` 是 #281 固定多仓单授权 mount 文件行范围
blame 库的最小只读 HTTP 薄接口，独立于 #282 SCIP、普通单仓
`GET /api/v1/file/blame`（§4.3）和 mount-history（§4.8），不改变库语义、
索引格式、默认 CLI（仅 #285 显式本地 loopback-only flag）、
Web/MCP/context/retained/热切或跨挂载 diff。

**显式 opt-in 与独立授权**：默认 router、retained HTTP、无 flag 的默认 CLI
`xref serve`、无 opt-in 嵌入方、仅 mount-history opt-in 均不注册本路由。
#285 增加与 #266 同模式的显式本地 loopback-only CLI 入口
`xref serve --mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT`（可重复）：仅在显式传入
至少一个 mapping 时注册；每个值只按**第一个 `=`** 分割为 mount key 与本地
root，保留合法绝对路径中后续的空格/Unicode/`=` 字节且不 trim/猜测；mount key
必须非空、<=4096 UTF-8 bytes、规范化 workspace-relative（非绝对、无反斜杠/
冒号/控制字符/空段/`.`/`..`）；root 必须按当前平台语义为绝对路径（Windows
drive/UNC 与 POSIX `/...`，不展开 `~`，拒绝相对）；重复 mount key 及空值/缺
`=` 等均在启动前失败并报告 `--mount-blame-root` 诊断。`--mount-blame-root`
与 `--mount-history-root` 各自独立存储/校验（`ServerOptions.mount_blame_roots`
独立于 `mount_history_roots`）：history-only 不启用 blame，blame-only 不启用
history；两者同时启用时各自只使用自己的 roots，同一 mount 若要两路由都可用
必须在两个 flag 中分别显式授权，绝不互借。非空 blame mappings 要求 `--bind`
为 loopback（IPv4/IPv6 `127.0.0.1`/`::1`；wildcard `0.0.0.0`/`::` 或
non-loopback 在打开 index pool/绑定 listener 前拒绝）；programmatic `serve()`
同样校验；默认无任何 opt-in 时 bind 行为不变。CLI 启用时通过共享 router
构造保留已有 `--root`/diff pair/paging/symbol names/tree/H2C/CORS/static 等
选项与默认 HTTP/1，不因新增 flag 丢失功能。嵌入方仍可显式调用
`router_with_workers_and_mount_file_blame(pool, static_dir, workers,
cors_origins, history_repo_root, authorized_mount_blame_roots)`，或同时启用
两路由的 `router_with_workers_and_mount_file_history_and_blame(...,
authorized_mount_history_roots, authorized_mount_blame_roots)`。构造函数/CLI
捕获固定加载 snapshot id 与本路由**独立**的完整
`AuthorizedMountRoot` mount→本地 Git root 列表；即使两路由同时启用，history
与 blame 各自只使用自己的授权 roots，不能互相借用/回退。未注册时无
`static_dir` 返回 axum 404，有 `static_dir` 走既有 SPA `index.html` HTML
fallback（200 HTML，绝非 mount-blame JSON）。Capabilities 仅在真实注册本
路由时新增 `features.mount_file_blame=true` 与
`endpoints[]` 中的 `/api/v1/file/mount-blame`；默认/retained/无 opt-in 保持
37 endpoints / 35 features / 76 limits，仅 history opt-in 只增加
`mount_file_history` 与该端点（37→38 endpoints / 35→36 features），本路由单独启用
同理但 feature/端点为 `mount_file_blame`/mount-blame（37→38/35→36），两者同时
显式启用为 39 endpoints / 37 features / 76 limits；每个 feature/endpoint 对由 schema/validator 独立
双向耦合，绝不暴露 root、授权 mapping、project 列表、object storage、host
path 或 Git stderr。capabilities 的 `limits` 不新增 blame/mount-blame 限制
（既有 `blame_max_lines=200`、`blame_max_output_bytes=262144`、
`blame_timeout_ms=5000` 不变）。

**请求**：方法为 `GET`；显式 `HEAD` handler 恒返回 `405` + `Allow: GET` +
空 body（非 JSON error envelope），不触发 admission/worker/store/session/Git；
其他非 GET 方法 405。严格 query whitelist 只允许且全部必填
`snapshot_id,path,start_line,end_line`（通过
`validate_mount_file_blame_query_parameters` + `ApiQuery`）：未知 key（含
`repo/root/commit/mount/project/revision/limit/max_lines/max_output_bytes/
timeout_ms/timeout` 等预算/选择参数）、重复已知 key（含 percent-encoded
拼写）、malformed percent、非法 UTF-8、缺失/非法/溢出数字均为 typed
`400 bad_request`，优先于 admission/Git。key/value 只做一次 form/percent
decode，不写回、不二次 decode；`+` 按 form 解码为空格，字面 `+` 编码一次为
`%2B`，字面 `%` 编码一次为 `%25`，Unicode/空格/`%2B` 原样保留，不做
trim/归一化/大小写折叠。`snapshot_id` 缺失/空/全 Rust `trim` 空白为 400；
非空白 pin 不 trim，按字节字面精确比较固定加载 snapshot id，错误/旧/
padded/wrapped pin 返回 `409 snapshot_mismatch`。`path` 必须非空且为
workspace-relative literal 完整路径（`mount + "/" + repo_relative_path`）：
<=4096 UTF-8 bytes、forward slash、非绝对/反斜杠/NUL/控制字符/空段/
`.`/`..`；字面冒号是普通路径字符（仅 mount identity key 禁止 `:`；现有索引
builder 的 colon 路径限制可能使此类合法路径未被捕获）；非法 path 为 400；
不归属任何捕获 mount 为 404 `not_found`；归 mount 但未在固定快照 store
捕获（含二进制/跳过文件、未捕获的合法冒号路径）为 404
`mount_file_uncaptured`。`start_line/end_line` 为必填 1-based inclusive
usize（>u64MAX 提取溢出 400）；要求 `end_line >= start_line`、span
<= fixed `max_lines=200` 且不超过实际文件 EOF；0/start>end/span>200/past EOF
均为 typed 400 `bad_request`，绝不 clamp 或返回空前缀 complete。服务预算固定
`FileBlameOptions::default()`：`max_lines=200`、`max_output_bytes=262144`
（256 KiB）、`timeout_ms=5000`（仅 Git 子进程预算，不是 HTTP SLO）；query
不允许任何预算参数扩大/覆盖。

**实现与错误**：handler 通过共享 admission/queue/固定 `Searcher` pin 调用
#281 `pinned_mount_file_blame_for_snapshot`（不改库语义），内部复用 #261
mount 归属/selection/clean provenance/捕获文件/绝对 project 名/授权 root
canonical 校验与 #78/#217 `pinned_file_blame` 默认只读 Git blame（无
`-M`/`-C`、无跨仓/额外 Git、无 fetch/checkout/status/rev-list/写对象；不读
CURRENT/live HEAD/worktree；不跨代回退、不 fallback 到单仓 blame 或
mount-history）。错误映射：400 `bad_request`（query/path/range/EOF）；
404 `not_found` / `mount_file_uncaptured`；409 `snapshot_mismatch`（错/旧/
padded pin）、`snapshot_revision_unavailable`（无效 recorded mount commit）、
`history_repository_unavailable`（非单 Git worktree top-level root）、
`history_repository_unsupported`（partial/promisor/不支持 blame.* 配置）、
`history_object_missing`（缺 recorded/ancestor commit/tree/blob object 或不可用
path object）、`mount_file_provenance_unavailable`（legacy/dirty/unknown/
invalid/嵌套重叠 workspace provenance 或绝对路径形态捕获 project 名，Git 前
拒绝且不回显 project 名）、`mount_file_authorization_unavailable`（缺失/
非法/重复/相对/错 root/同 OID alternate checkout/root mapping）；500
`history_git_unsupported`（Git <2.45/无法解析版本）或脱敏 `internal`
（fixed Git command/malformed porcelain/snapshot metadata）；503 `busy`
（retryable=true + Retry-After）。所有错误使用既有 closed error envelope 且
消息脱敏，不泄漏本地绝对 root、host path、workspace provenance 或 Git
stderr；不转成空 200 成功。能在 Git 前判定的 pin/query/path/range(0/
start>end/span>200)/mount/provenance/授权/root 拒绝均零 Git 子进程（真实
`GIT_TRACE` 测试）；past-EOF 需读取固定 tree 判定，失败前仅执行共享只读
allowlist 查询且无写/fetch。HEAD 无 Git/无 worker 副作用。

**响应（200，闭集 19 字段）**：`snapshot_id`、`mount`（工作区相对 mount
identity）、`project_name`（捕获 manifest 项目元数据；绝对路径形态已
fail closed 且永不回显）、`recorded_commit`（该 mount 实际 clean 捕获 commit
完整 lowercase 40/64-hex OID）、`workspace_path`（literal 请求 workspace
路径）、`repo_relative_path`（mount 内 literal 路径，`workspace_path ==
mount + "/" + repo_relative_path`）、`start_line`、`end_line`、`max_lines`
（const 200）、`max_output_bytes`（const 262144）、`timeout_ms`（const 5000）、
`lines[]`（闭集 4 字段 `{line_number,commit,source_path,original_line}`，从
start_line 连续覆盖请求范围，最多 200 条；`source_path` 是该 mount repo 内
porcelain filename 原样值，不加强 mount 前缀、不保证等于请求路径——whole-file
rename 时保留早期源路径，不伪造跨挂载 permalink）、`output_bytes`（stdout
pipe 字节数，0..=262144，满足完整 LF 终止 porcelain 记录保守下界及 cap/
timeout 耦合）、`complete`、`truncated`、`shallow`、
`moves_copies_followed=false`、固定 `attribution_note` 与
`incomplete_reasons[]`（`output_byte_limit_reached`、`timeout_reached`、
`shallow_repository` 固定顺序/唯一/coupling）。语义与 #217 FileBlame core
一致：非 truncated（含 shallow-only incomplete）必须完整覆盖请求范围；仅
output cap/timeout truncated 可返回连续完整记录前缀（可空）；incomplete 不
伪装 complete，partial/shallow/cap/EOF 保持原结果/错误语义。响应绝不包含
top-level `path`、root/source_root/authorization/workspace_repositories/
source_revision/permalink/源码文本/author/commit message/cursor/Git stderr。
Schema：`docs/api/schemas/mount-blame-response.schema.json`；OpenAPI path
`get`/`head` 及参数/错误 enum 同步更新；独立
`check_mount_blame_data_semantics` 校验闭集 identity/path/project 关系并投影
到 `check_file_blame_data_semantics`（声明 JSON Schema 本身不证明 cross-field
语义）。

**测试与限制**：`crates/xref-server/tests/file_mount_blame.rs` 真实临时公开
Git 多仓（同 project、同文件名、同 OID 不同授权 checkout、`a`/`a2` 近邻、
Unicode/空格/`+`/literal `%2B`、whole-file rename、CRLF/最后一行无 LF、
固定 A/B 旧代、live HEAD C/dirty/CURRENT、真实 linked worktree）通过真实
loopback TCP 与 #281 库、原生 `git blame --line-porcelain`/raw blob 独立
oracle 对拍；覆盖默认/静态 fallback、仅 history opt-in 不等于 blame opt-in、
两路由同时启用各自授权不混借、query/pin/path/range/授权/provenance/绝对
project/overlap/partial/promisor/shallow/output-cap/missing object 错误、
隐私/无 stderr、HEAD/POST、只读指纹；`file_mount_blame_trace.rs` 单进程
`GIT_TRACE` 证明全部 Git 前拒绝零 Git，正例只含只读 blame/查询命令且无
fetch/checkout/status/rev-list/写对象。`MountBlameSchemaContractTest` 覆盖
schema/OpenAPI/语义与 capabilities 独立耦合；#285 另在
`crates/xref-cli/tests/mount_blame_serve.rs` 用真实 `xref serve
--mount-blame-root` 子进程 + loopback TCP 覆盖 default/history-only/
blame-only/both 四模式、独立/同 mount 双显式授权、A/B 旧代+live dirty+C、
same OID/近邻/rename/Unicode/space/`+`/`%2B`/CRLF/no-LF、真实 Git oracle、
HEAD、Git trace 零 Git 拒绝与读写指纹；`mount_blame_serve_config.rs` 覆盖
programmatic `serve()` 校验/loopback。限制：显式 opt-in CLI flag 与 embedding
HTTP；默认 CLI/retained/Web/MCP/context/热切/跨挂载 diff/blame/全树/自动授权
不变；
不支持 relocated clone/同 OID alternate root/Repo+shallow/promisor 等未声明
组合；平台 Git 配置按既有测试持久化（`core.autocrlf=false`/
`core.precomposeunicode=false`/`core.ignorecase=false`/`core.quotepath=false`/
`commit.gpgsign=false`）；真实执行依赖本机 git >=2.45。

## 4.10 `GET /api/v1/file/mount-diff`（#292，显式 embedder fixed-pair opt-in）

独立只读 HTTP 薄适配，调用 #290
`pinned_mount_file_diff_for_snapshots`；不改变 §4.4 单仓 `file/diff`、
§4.8/§4.9 mount-history/blame 或默认/retained router，不新增 CLI/Web/MCP，
不做热切、自动选代、跨 mount/全仓 diff 或授权扩大。仅显式调用
`router_with_workers_and_mount_file_diff(old_pool, new_pool, static_dir,
workers, cors_origins, authorized_mount_roots)` 时注册；old/new 均为已加载
不可变固定 pool（各自持有 reader lease），请求不可指定 root/mount/project/
commit/revision/HEAD/CURRENT。A=A 为合法固定 pair，走同一双端 pin/授权/preflight
路径，结果 `same_blob=true`。同一 pool 仅按构造时 `Arc::ptr_eq` 身份复用当前
serving Searcher（不再二次 checkout，容量 1 的同一 pool A=A 连续请求均 200）；
不同 capture 即使同 label 也独立获取，独立 old pool 暂忙时返回 typed 503
`busy`（retryable=true、`Retry-After: 1`），释放后恢复 200。

- **请求**：严格白名单必填 `old_snapshot_id`/`new_snapshot_id`/literal workspace
  `path`，可选 bounded #80 `max_output_bytes`（1..=1048576 default 262144）、
  `max_lines`（1..=10000 default 2000）、`timeout_ms`（1..=30000 default 5000），
  `context_lines` 固定 3；一次 form/percent decode，不 trim、不二次 decode；
  未知/重复/畸形/超限/空/符号/小数 option 400 不 clamp；缺/空/纯空白 pin 或空
  path 400；非空 raw pin 逐字节比较，错/交换/重复端/padded/未知 pin 409
  `snapshot_mismatch`（Git 前）；HEAD 显式 405 `Allow: GET` 空 body，零
  admission/store/reader/Git 工作。
- **200**：闭集 26 字段 `mount-file-diff-response.schema.json`：`old_snapshot_id`、
  `new_snapshot_id`、`mount`、`project_name`、`old_recorded_commit`、
  `new_recorded_commit`、`workspace_path`、`repo_relative_path`、`path`、
  `old_commit`、`new_commit`、`old_blob`、`new_blob`、`same_blob`、
  `context_lines`、`max_output_bytes`、`max_lines`、`timeout_ms`、`hunks`、
  `output_bytes`、`line_count`、`complete`、`truncated`、`shallow`、`diff_note`、
  `incomplete_reasons`。完整保留 #80/#290 bounded diff 语义（add/delete/rename/
  mode-only/binary typed fail-closed；预算 partial 保留完整 hunk 且不冒充完整；
  shallow same_blob 显式 incomplete）；不返回 local root/授权映射/provenance 块/
  Git stderr/主机路径。独立 `check_mount_file_diff_data_semantics` 委托
  `check_file_diff_data_semantics`（参数化实际预算）并校验身份/path/commit/
  options 关系。
- **错误**：400 `bad_request`；404 `not_found`（无 mount 归属）或
  `mount_file_uncaptured`（任一端未捕获/该侧缺失均不猜 deletion/rename/空 blob）；
  409 `snapshot_mismatch`/`snapshot_revision_unavailable`/
  `history_repository_unavailable`/`history_repository_unsupported`/
  `history_object_missing`/`file_diff_repository_identity_mismatch`/
  `file_diff_unsupported_change`/`file_diff_non_text_blob`/
  `file_diff_input_too_large`/`mount_file_provenance_unavailable`/
  `mount_file_authorization_unavailable`；500 `history_git_unsupported`/
  sanitized `internal`；503 `busy`。所有错误消息脱敏，绝不回显 root/映射/
  Git stderr/账号/机器配置；身份/provenance/授权/hash preflight 拒绝零 Git。
- **CLI（#294）**：`xref serve -i <index> --bind 127.0.0.1 --snapshot <new> \
  --mount-diff-old-snapshot <old> --mount-diff-root MOUNT=ABSOLUTE_LOCAL_ROOT ...`
  显式 opt-in；要求显式新代（无隐式或字面 CURRENT）、非空非 CURRENT 旧代和至少一个
  独立映射，缺少伙伴/非法/重复/相对 mapping/非 loopback/未知 generation 在 index load/bind
  前非零拒绝；三套 history/blame/diff 授权列表互不借用，existing `--root`、
  mount-history/blame、paged/symbol/tree/h2c/static/CORS 等旗标保持语义并可共存；
  单仓 `--file-diff-old-snapshot` 与 mount-diff 不支持同进程组合，启动前非零拒绝
  并指明两个 flag；A=A 复用实际同一 serving pool Arc，不同代独立 required reader lease。
- **capabilities**：默认仍 37 endpoints / 35 features / 76 limits；仅注册时增加
  `/api/v1/file/mount-diff`、`features.mount_file_diff=true`（38/36/76）与闭集
  `mount_file_diff_pair{old_snapshot_id,new_snapshot_id}`（new 必须等于顶层
  `snapshot_id`，A=A 允许），不暴露 roots/mappings/limits。与现有
  `file_diff_pair`/mount-history/mount-blame 独立。
- **测试**：`crates/xref-server/tests/file_mount_diff.rs`（真实两同名相邻
  mount、固定 A/B、Unicode/CRLF/no-LF、same blob、mode-only、missing blob、
  错/交换 pin、未捕获/真正缺失、授权/alternate root、A=A、旧 pin/dirty live、
  raw Git/库 JSON oracle、真实 loopback TCP、`GIT_TRACE` 零 Git/只读命令与
  同容量 1 pool A=A、不同 pool A=A、old pool 暂忙 503/恢复、双 pool 连接释放）
  及 `tools/test_api_v1_schema.py` 的
  `MountFileDiffSchemaContractTest`。详见 `docs/mount-file-diff-http.md`。
  明确限制：仅显式 embedder HTTP opt-in fixed pair；无 CLI/Web/MCP、retained
  自动路由、hot switch、跨 mount/全仓 diff、分页/cursor 或公开部署扩大。

## 4.11 `GET /api/v1/symbols/relationship-neighborhood`（#293，默认固定快照单 origin 有界双跳原始 SCIP 关系邻域）

独立默认只读 HTTP 薄适配，调用 #282
`Searcher::relationship_neighborhood`（`crates/xref-index/src/relationship_neighborhood.rs`）；
不改变 #63 单跳 `GET /api/v1/relationships`、retained router、CLI/Web/MCP/context、
索引格式或任何其他路由，不提供推断调用图、跨 origin 合并或自动分页。它只返回
一个显式非空 origin、一个固定方向（incoming/outgoing）的已存储原始
`symbol_relationships` 证据，最多两跳（默认 1），由 depth/node/edge/compact
输出字节预算显式限定；这是 **bounded raw neighborhood，不是完整调用图**。

- **请求**：严格 query 白名单，只接受必填 `snapshot_id`、`symbol_id`、`origin`、
  `direction` 与可选 `depth`（default 1，1..=2）、`max_nodes`（default/max 64，
  1..=64，含 root）、`max_edges`（default/max 100，1..=100）、`max_output_bytes`
  （default/max 262144，1..=262144）。一次 form/percent decode；未知/重复/
  畸形/非法 UTF-8 key 或 value 的结构/编码错误在 shared admission 前直接
  typed 400；其余字段语义由 shared admission worker 在 pin 校验后执行：缺/空
  `snapshot_id` 400，非空 raw pin 逐字节比较不 trim，错/padded/旧/`CURRENT` pin
  409 `snapshot_mismatch` 优先于 symbol_id/origin/direction/options 校验（普通
  worker 内字段/数值 400 会消耗一条 admission queue entry）。`symbol_id` 复用
  #286 的严格正 ASCII
  十进制 i64 解析（不经浮点/舍入，缺失/空/0/负号/小数/hex/空白/溢出 400）。
  `origin` 必填非空、原样透传不 trim/不归一化、NUL 400；未知非空 origin 是合法
  完整 root-only 200，不是错误。`direction` 只接受 `incoming`/`outgoing`（区分
  大小写，其他值 400 且固定不回声消息）。options 严格十进制、不 clamp，
  空/符号/小数/空白/溢出/0/超硬上限均 400；`max_output_bytes` 小于 root-only
  最小投影时 typed 400（不返回超预算或截断 payload）。
- **200**：闭集 13 字段 `docs/api/schemas/relationship-neighborhood-response.schema.json`：
  `snapshot_id`、`root_symbol_id`、`origin`、`direction`、`depth`、`max_nodes`、
  `max_edges`、`max_output_bytes`、`nodes`（每项闭集 `symbol_id`/`depth`，
  discovery order、root depth 0、最小发现深度、唯一 symbol_id）、`edges`
  （每项闭集 12 字段，复用 #282 `RelationshipEdge` 原始投影：`relationship_id`、
  `origin`、原始 `source_symbol`/`target_symbol`、`source_symbol_id`/
  `target_symbol_id`、`source_file_id`、可空 `source_file`、四个原始 flags；
  BFS 展开顺序/节点内 `relationship_id` 升序、唯一 id、`origin` 必须等于
  请求 origin、平行 evidence/自环/回边保留、每个 edge 两端都必须在返回
  `nodes` 中；incoming 保留真实 source→target 方向不倒写）、`output_bytes`
  （精确等于 `{root_symbol_id,nodes,edges}` canonical compact UTF-8 JSON 字节数，
  不含回显/partial/work/HTTP 字节）、可空 `partial`（闭集 `reason`
  `node_budget`/`edge_budget`/`output_byte_budget` + `expanded_nodes`/
  `unexpanded_nodes`）、`work`（闭集 7 字段：固定
  `algorithm=sqlite_symbol_relationships_origin_index_bfs`、`expanded_nodes`、
  `unexpanded_nodes`、`adjacency_queries`、`candidate_rows_read`、
  `candidate_rows_evaluated`、`sqlite_vm_steps`）。不返回 endpoint 位置/span/
  line-col、L1 推断调用、跨 origin 边、全树/跨 mount 图、cursor/session/自动
  续页或换代。`partial=null` 表示请求 depth 范围内已搜索完成；partial 只含完整
  前缀且不冒充完整；unknown origin 与已知 handle 零匹配边返回完整 root-only
  200（`expanded_nodes=1`、`adjacency_queries=1`）。独立
  `check_relationship_neighborhood_data_semantics` 校验闭集/节点最小发现深度与
  父边证据/BFS 顺序（节点 depth 非降、边按 expanded node discovery 顺序分批且组内
  `relationship_id` 严格升序而不要求全局 ID 升序、非 root 节点首现顺序等于节点
  discovery 顺序，保留 diamond/cycle/平行边与 incoming 方向）/边两端在节点集/
  origin 纯洁性/方向深度约束/精确 compact bytes/双侧 work 界
  （`expanded_nodes>=1`、`adjacency_queries==expanded_nodes`、
  `expanded+unexpanded==in-scope 非叶节点数`、`rows_evaluated<=rows_read<=
  expanded_nodes*(max_edges+1)`、`rows_evaluated>=len(edges)`、complete 时
  `unexpanded=0` 且 `rows_read==rows_evaluated`、`sqlite_vm_steps>=expanded_nodes`、
  partial 与 work 展开计数一致）及 cap 专属必要条件（`node_budget`/
  `output_byte_budget` 要求 `len(edges)<max_edges` 且恰多评价一条未加入候选边；
  `edge_budget` 要求 `len(edges)==max_edges`、全部返回边已评价且恰有 1 条未评价
  lookahead 行；`node_budget` 另外要求 `len(nodes)==max_nodes`；未知 origin 0/0
  root-only 只能为 complete `partial=null`）。
- **错误**：400 `bad_request`；404 `not_found`（未知 symbol_id）；409
  `snapshot_mismatch` 或 `relationship_origin_index_missing`（旧 format-22 缺
  Outgoing `idx_relationships_source_origin` / Incoming
  `idx_relationships_target_origin` 时 fail-closed，保留 fresh index + 原 origin
  重导指引，不静默慢扫描或空成功）；500 sanitized `internal`；503 `busy`。
  所有错误消息脱敏，不含 SQL、本机路径、账号、机器配置或原始库错误；所有非 GET
  方法（含 HEAD/POST/PUT/DELETE/PATCH/OPTIONS）统一显式 405 `Allow: GET` 空
  body，零 query 提取/admission/DB 工作。
- **capabilities**：默认增加该 endpoint、`features.relationship_neighborhood=true`
  与 5 个编译期 limits（`relationship_neighborhood_depth_default=1`、
  `depth_max=2`、`nodes_max=64`、`edges_max=100`、
  `output_bytes_max=262144`）；默认 capabilities 为 37 endpoints / 35 features /
  76 limits，可选 mount 路由各自独立增加 endpoint+feature（最多 40/38/76）。
- **测试**：`crates/xref-server/tests/relationship_neighborhood.rs`（真实临时 Git
  + SCIP importer 两 origins A/B、Unicode/空格/+/%2B、外部 placeholder、long raw、
  diamond/cycle/self-loop/parallel flags、incoming/outgoing、depth1 与 #63
  `relationships_one_hop` 对拍、depth2 与独立 raw SQLite/BFS oracle 对拍、真实
  loopback TCP 与库 JSON/精确 bytes/work 对拍、K/K+1 节点/边/bytes partial、
  未知 origin/handle、错/padded pin、旧 format-22 缺索引 typed 409、重复/畸形
  query、结构 400 零 admission/worker 400 单 admission/wrong pin 优先、所有
  非 GET 方法 405 `Allow: GET` 空 body 零 admission、typed 503/连接回收等负控）
  与 `tools/test_api_v1_schema.py` 的
  `RelationshipNeighborhoodSchemaContractTest`。MCP 薄适配
  `openxref_relationship_neighborhood`（#296）见 MCP 章节及
  `docs/relationship-neighborhood-http.md` 的 MCP sibling 一节，不改变本 HTTP 路由。
  Web 独立只读面板（#297）消费同一路由，`features.relationship_neighborhood` +
  对应 endpoint + 5 个固定 bounded limits 三重门禁，显式 raw origin/direction/
  depth 一次编码，闭集 13 字段与语义严格验证后 text-only 渲染 raw metadata/
  partial/work，与 #129 单跳独立互斥；详见
  `docs/web-relationship-neighborhood.md`。详见
  `docs/relationship-neighborhood-http.md`。

## 5. `GET /api/v1/xref/spans`

请求：`path`、`start_line`、`end_line`、`origin?`、`snapshot_id?`、`cap?`。

`start_line` 先做上界校验，再用 saturating arithmetic 计算默认/最大 end；
`usize::MAX`、start>end 等非法范围返回 typed `400`，不会 panic 或落到 500。
`start_line == total_lines` 合法，返回空 `spans/includes`。

- `cap` 只能降低服务端硬上限 `MAX_SPANS=20000`，不能提高。
- Store 只扫描最多 `SPANS_PAGE_EVIDENCE_ROW_BUDGET=16384` 条 span 证据行；
  该预算按 definition 层和 reference 层分别计算（各加一个 sentinel，总计
  最多 32770 行）。HTTP 响应**先序列化 spans，再用剩余预算序列化 includes**，
  两数组加 envelope 总计严格不超过 `MAX_SPANS_RESPONSE_BYTES=2 MiB`（为
  envelope 预留固定余量；`response_bytes` 只统计已序列化的项字节数）。
  include Store cutoff、include HTTP cutoff、span Store cutoff 和 span HTTP
  cutoff 分别追踪：响应有独立 `includes_truncated` / `spans_truncated`，
  总 `truncated`/`complete` 由二者合成，`partial_reason` 用结构化前缀
  `spans_budget:` / `includes_budget:` 逐项说明真实原因（可同时出现）。
  无效 include decoration 只计入 `includes_skipped_invalid`，既不是 include
  预算截断，也不是 span 截断。
- includes 很大时不会挤空 spans：spans 始终优先占预算；include-only cutoff
  或 include byte cutoff 只把 `includes_truncated` 置 true，不会把
  `spans_truncated` 置 true。spans 自身被 cap、evidence row budget、segment
  cap/budget 或 span 序列化 byte budget 截断时才是 `spans_truncated=true`。
  空页面若单项本身超过预算，会通过 `truncated=true`/`partial_reason` 明确
  说明，不伪称完成。
- include rows 最多 `INCLUDES_PAGE_ROW_MAX=4096`，target 字节最多 2 MiB。
  `response_bytes` 是已序列化的 spans/includes 项 JSON 字节数，`work` 给出
  definition/reference/include 行数与 include target 字节数。
- `spans` 是轻量摘要：每个 span 只带状态/identity 摘要，**不带完整 targets、
  definitions 或 refs**。点击后必须查 `/api/v1/xref` 或 `/api/v1/refs`。
- `includes` 是同一窗口内的 include/import 边。

返回：

```json
{
  "snapshot_id": "gen-...",
  "path": "src/a.c",
  "start_line": 0,
  "end_line": 200,
  "complete": true,
  "truncated": false,
  "spans": [
    {
      "start_line": 12,
      "start_character": 4,
      "end_line": 12,
      "end_character": 9,
      "name": "panic",
      "kind": "function",
      "role": "reference",
      "status": "resolved",
      "symbol_id": 123,
      "candidate_count": 1,
      "candidate_count_raw": 1,
      "origins": ["l1"],
      "scheme": "l1",
      "confidence": "heuristic",
      "confidence_scope": "current",
      "incomplete": false,
      "partial_reason": null,
      "primary_is_final": true,
      "candidates_truncated": false
    }
  ],
  "includes": [
    {
      "start_line": 3,
      "start_character": 10,
      "end_line": 3,
      "end_character": 21,
      "target": "sys/param.h",
      "quoted": false
    }
  ]
}
```

状态：

| status | 含义 | 可点击 |
|---|---|---|
| `resolved` | 恰好一个 identity | 是 |
| `ambiguous` | 多个候选 | 是，先选候选 |
| `unresolved` | 尝试过但无候选 | 否 |
| `unsupported` | 语言/构造未实现或证据不足 | 否 |

span/point 统一证据求值与预算语义：

- **统一求值器**：point、refs occurrence 摘要和 spans 的每段重叠求值都调用
  同一个 store 级纯函数 `evaluate_overlap_evidence`。规则以 point 为准：
  定义位置优先于引用；引用侧只有一个一致的 resolved primary 时（即使另有
  ambiguous occurrence）结果为 `resolved`，多个冲突 resolved primary 或没有
  resolved primary 但有候选时为 `ambiguous`，否则按证据为 `unsupported` /
  `unresolved`。禁止各视图自行写 status 判定。
- **span 是位置级 point 的保守下界**：对每个 span，合并 span 边界与该 span
  内所有 overlapping occurrence 的 start/end 边界，按半开区间分段；每段取
  该段 active occurrence 集合调用同一纯函数。只有当**每一段**都是
  `resolved(P)` 且 primary 相同，span 才标 `resolved(P)` 并给出
  `symbol_id=P`。否则按可点性保守降级：只要存在 resolved 段或 ambiguous 段
  （含多 primary 冲突、不同 resolved primary、resolved 与非 resolved 混合段），
  span 标 `ambiguous` 且 `symbol_id=null`；若没有任何 resolved/ambiguous
  段，则存在 unsupported 段时标 `unsupported`（同时存在 unresolved 段时
  unsupported 优先，状态更具体），纯 unresolved 段才标 `unresolved`——两种
  非候选状态都不可点，与 point 在这些位置的结果一致。证据不完整或 segment
  cap/budget 命中时仍按下面的规则保守标 `ambiguous` + `incomplete`。
  `candidate_count` 是各段可见规范化候选的并集下界；`resolved` span 的
  `candidate_count` 可能大于某个单独位置点查的值。span 的
  `confidence`/`scheme` 只在唯一 primary 时给出；ambiguous span 为 `null`。
- **分段上限**：每 span 最多求值 `MAX_SPAN_EVIDENCE_SEGMENTS=64` 个初等段，
  每页累计最多 `SPANS_PAGE_SEGMENT_BUDGET=131072` 段。任一上限命中时该 span
  保守标 `ambiguous`、`symbol_id=null`、`incomplete=true`、
  `candidates_truncated=true`、`partial_reason` 分别包含 `segment cap` 或
  `segment budget`，页面 `spans_truncated=true`；绝不静默 `resolved`。
  由于页级预算按 span 顺序消耗，**同一 span 在不同窗口或不同 `cap` 下可能
  一次 resolved、另一次 ambiguous+partial**；这是预算与保守下界的预期结果，
  不是状态漂移。
- **候选计数口径**：`candidate_count` 在可观察证据上统一为 `Some(n)`（含
  `0`/`1`），仅当没有 occurrence 或证据完全不可观察时为 `null`。唯一定义
  span 为 `Some(1)`，`candidate_count_raw` 也为 `Some(1)`；多定义/
  多候选为观察到的规范化唯一 identity 数；存在 unresolved 引用但零候选为
  `Some(0)`。`candidate_count_raw` 是截断前诊断计数，未记录时回退为
  observed known count。`candidates_truncated=true` 表示 index-time 候选截断
  或 segment cap 可能截断候选；它与页面 `truncated`、span `incomplete` 是
  不同标记。
- `truncated=true` 表示 spans 被页面 cap、evidence row/segment budget、span
  byte budget 之一截断，或 includes 被 include Store/byte budget 截断；
  它本身不说明当前某个 span 的证据不完整。`incomplete=true` 表示当前 span
  自身证据不完整（row budget 切到、cap 外 omitted range 与它相交、segment
  cap/budget 命中）；此时 `primary_is_final=false`、status 保守为
  `ambiguous`、`symbol_id=null`，客户端不得自动导航。页面 `partial_reason`
  用 `spans_budget:` / `includes_budget:` 前缀区分来源；两者可同时出现，
  且 `complete=true` ⇔ 三个 truncated 标志全 false 且 `partial_reason=null`。
- span 选择先按 distinct `(start_byte,end_byte)` 单元取 cap+1 个，再读取
  每个单元在有效 origins 下的完整 ref/target 行。第 cap+1 个边界单元也参与
  分段求值，再截断到 cap；同 range 的多个 origin 不会因为没有填满 cap 而被
  提前切开，边界上的真实 overlap 也不会被 page cap 伪装成 resolved。
- 对 page cap 之外的 range，先 probe 每层最早的 omitted `start_byte`。若它
  小于返回 span 的 `end_byte`，只把可能相交的 span 标为 overlap-coverage
  partial（reference span 同时考虑 definition 层，因为未读定义会在点查中优先）；
  由于 range 按 start 排序，更后面的 range 不可能再相交，普通 page cap 不会
  把整页标 partial。
- 同范围 definition 优先于 reference；reference 与 definition 部分重叠时
  按分段 point 结果取保守下界（例如 def 区间内为 resolved(D)、def 外为
  resolved(R) 时整个 reference span 为 ambiguous）。
- 无任何 occurrence 的空白位置 point 返回 `unresolved`、`candidate_count=null`、
  `candidate_count_raw=null`。

## 6. `GET /api/v1/xref`

请求：`path`、`line`、`character`（均 0-based）、`origin?`、
`snapshot_id?`。

返回：`status`、`primary_symbol_id`、`refs_for`、`candidate_count`（已存规范化
target 数）、`candidate_count_raw`（截断前原始计数；未记录时回退 observed
known count，诊断用）、`candidates_truncated`、`via_reference`、`targets[]`。

机器可读契约（#186）：`GET /api/v1/xref` 200 与 `POST /api/v1/context`
`kind=xref` 成功 item 的 `data` 共用闭集
`docs/api/schemas/xref-response.schema.json`（OpenAPI 已补声明该既有 GET
路由；成功 shape 完全一致，context 预算耗尽会转为 item error，不存在另一套
partial success shape）。顶层 10 字段、target 15 字段、`location`（7 字段）
与 `definition`/`definitions`/`locations` 的 evidence location（11 字段）
分别建模；`refs_endpoint` 固定 `/api/v1/refs`；`refs_for == primary_symbol_id`、
`definition == definitions[0]`（仅当 definitions 恰好 1 项）、definitions 是
locations 子集、坐标顺序与 raw blob 对拍等跨字段不变量由真实 TCP 测试验证。

**有意的口径变更（相对旧 #14/#49 行为）**：存在 unresolved 引用但 0 候选的
位置，point 的 `candidate_count`/`candidate_count_raw` 从 `null` 统一为
`Some(0)`；唯一定义位置仍为 `Some(1)`/`Some(1)`，多候选为规范化唯一
identity 数；只有完全没有 occurrence 的空白位置或证据完全不可观察时才为
`null`。依赖 `candidate_count == null` 判断“不适用”的外部客户端需按新口径
适配；`status`/`primary_symbol_id`/`targets` 的主语义未变。point 与 spans
使用同一纯函数计算 status/primary/count/truncation。

`targets[]` 字段：

- `symbol_id`、`rank`、`name`、`kind`、`role`、`scheme`、`raw_symbol`、
  `origins`、`via`（L1→SCIP alias 时为 `l1+scip`）。
- `confidence` + `confidence_scope`：当前语义，规则同上。
- `location`：点击/引用位置的代表 location，可能是声明位置；external 为
  `null`。
- `definition`：仅当该 target 在有效 origins 下**恰好一个** definition 时
  返回；多个 definition 时为 `null`。
- `definitions[]`：所有有效 definition，每个带 `path`、字节范围、0-based
  UTF-16 范围、`origins`、`confidence`、`confidence_scope`。origin 过滤
  先于位置去重，同一位置的多个有效 origin 聚合。
- `locations[]`：该 identity 在有效 origins 下的**所有** declaration 和
  definition，每项额外带 `role`（`definition`/`declaration`）。C 头文件原型
  与 `.c` 实现共享同一个 symbol id，因此两个位置会同时返回；UI 不应只显示
  自动选中的 definition 而隐藏声明。底层 location 查询有显式硬行数上限
  `SYMBOL_LOCATIONS_ROW_LIMIT=4096`；超过时 fail closed（不静默截断）。

UI 契约：

- `status=resolved` 且存在 definition：可自动跳到 definition 并加载 refs。
- 存在多个 location（例如头文件声明 + 源文件定义）时，右侧详情必须同时列出
  其它 location 及其 `role`，不能只显示自动选中的 definition；同时提供
  “Search all occurrences” 入口，跳到按名称的全文搜索结果页。
- 多个 definition：显示 `choose a definition`，不静默选第一条。
- 只有声明位置、没有 definition：显示声明位置作为手动导航备选，不显示
  `external`。
- 真正 external（无 location/definition）：显示 external，不自动跳转；仍可
  查看 refs。
- 点击位置是声明时，导航使用 `definition`，不是点击的 occurrence。

## 6.1 `POST /api/v1/context`

最小 bounded Agent context 批量读取（组合既有 file window、point xref、
pinned refs 第一页或 explicit exact_path refs 显式 v2 cursor 续页、固定快照
单跳 relationships 第一页、有界首屏 search，以及 #270 固定快照
symbol_location 位置证据）。

请求体（JSON，强制显式 `snapshot_id`；未知字段/未知 `kind` 返回 400）：

```json
{
  "snapshot_id": "gen-...",
  "items": [
    {"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 50},
    {"kind": "xref", "path": "src/a.c", "line": 0, "character": 13, "origin": "l1"},
    {"kind": "refs", "symbol_id": 42, "limit": 100, "origin": "l1"},
    {"kind": "refs", "symbol_id": 42, "limit": 100, "origin": "l1", "exact_path": "src/a.c"},
    {"kind": "refs", "symbol_id": 42, "limit": 100, "exact_path": "src/a.c", "cursor": "refs1:<server-issued-v2>"},
    {"kind": "relationships", "symbol_id": 42, "direction": "outgoing", "origin": "l1", "limit": 20},
    {"kind": "search", "q": "needle", "limit": 100},
    {"kind": "symbol_location", "symbol_id": 42}
  ]
}
```

- **Content-Type**：缺失或不支持的 `Content-Type` 在读取 body 前返回
  `415 unsupported_media_type`（typed error，`retryable=false`）；接受
  `application/json`（大小写不敏感）以及带 `; charset=...` 等参数形式，拒绝
  `application/json-patch+json`、`text/plain` 等。
- **有界 body 读取**：body 读取独立于 admission（不占 worker permit），但受
  固定字节上限 256 KiB 与固定总读超时 `CONTEXT_BODY_READ_TIMEOUT_MS=5000`
  约束；`Content-Length` 预先超过上限直接在读取前 `413 request_too_large`，
  流式/实际读取超限也 `413`，读超时返回 `400 bad_request`（typed error，不挂住
  连接）；这些请求级检查都不读取任何 item。
- `snapshot_id` 必须是当前 loaded snapshot，缺失/空串为 `400 bad_request`，
  不匹配为 `409 snapshot_mismatch`（在任何 item 读取前拒绝，不跨代）。
- `items` 长度必须为 `1..=16`；JSON 非法同样在读取前 `400`。
- 每个 item 复用单路由语义：`file` 与 `GET /api/v1/file` 同一窗口/行数上限
  （默认 2000、硬上限 5000、空末页/反向范围语义一致）；`xref` 与
  `GET /api/v1/xref` 共用 `point_xref_json`（0-based UTF-16、origin 过滤、
  targets/ranges/evidence 一致）；`refs` 与 `GET /api/v1/refs` 共用
  `build_refs_page_json`（legacy 无路径模式）/`refs_exact_path_page_in` +
  `build_refs_exact_path_page_json`（`exact_path` 模式）。#186 起
  `context-response.schema.json` 在 `ok=true` 且 `kind=file` 时以 `$ref` 复用
  `docs/api/schemas/file-response.schema.json`、`kind=xref` 时复用
  `xref-response.schema.json`；#187 起 `kind=refs` 以 `$ref` 复用
  `docs/api/schemas/refs-response.schema.json`（与同 pin 的 GET 响应逐字段
  一致，legacy 与 exact_path 是闭集 `oneOf` 的两个分支）；#189 起
  `kind=relationships` 以 `$ref` 复用
  `docs/api/schemas/relationships-response.schema.json`（与同 pin 的 GET
  relationships 响应逐字段一致）；error item 仍用未改动的
  `context-item-error.schema.json`，`complete`/`limit_status` 及既有 item
  错误/分页语义不变。`refs`（#66）字段为 `symbol_id`（必填）、可选 `limit`、
  可选 `origin`（以及 #150 可选字面 `exact_path` / #267 可选显式 `cursor`）；
  缺 `exact_path` 时仅支持 pinned snapshot 中已存在 symbol 的旧第一页，
  `offset`/`cursor` 均为未知字段，在请求解析阶段 400 且不读取任何 item；
  带 `exact_path` 时 `offset` 冲突/`cursor` 续页见下两条 item-local 语义。
  缺 `exact_path` 时完全保持旧 schema/请求/响应/行为：
  其 `data` 与同 snapshot 的
  `GET /api/v1/refs?symbol_id=...&limit=...&origin=...` 首屏响应逐字段一致
  （含 `requested_symbol_id`/`references`/`next_cursor`/`next_offset`/
  `complete`/`evidence_budget_reached`/`evidence_complete`/
  `response_bytes`/`partial_reason`/`work`，不新增 `exact_path`/`terminal`
  字段），复用 refs 的 limit 默认 100/clamp 到 1..1000、每页
  row/target-row/evidence 预算与 256 KiB 单项 / 2 MiB 页面字节上限。
  `refs` item 的 `data.complete=false`/`next_cursor` 是 refs 单页 partial，
  由调用方用 `GET /api/v1/refs` 继续翻页；不使 batch 顶层 `complete` 变
  false（顶层 `complete` 只表示 batch 是否因累计预算而中止）。
  - **可选字面 `exact_path`（#150）**：仅在 refs item 的 JSON 字段确实出现
    时进入 exact 模式；该字段按原始 JSON 字段存在性检查（不把显式 `null`
    当缺席）。必须是 JSON 字符串：`null`/数字/bool/数组/对象为 item-local
    typed `bad_request`（`retryable=false`，message 为 `exact_path must be a
    string when provided; null or non-string values are not accepted`），绝不
    回落旧模式；空串为 item-local `bad_request`（message
    `exact_path is required to be non-empty`）；非法/超限（>4096 UTF-8 字节）/
    含 control/NUL/绝对路径/`..`/`//`/`\`/`:` 等路径为 item-local
    `bad_request`，message 与 `GET /api/v1/refs?exact_path=...` 逐字一致
    （`invalid exact_path: path must be a normalized index-relative path ...`）；
    4096 字节边界接受（无命中为完整空），4097 及以上拒绝。路径是字面 UTF-8
    索引内相对路径：不 trim、不大小写折叠、不做 Unicode NFC/NFD 归一化、不做
    percent/二次 decode；CJK、空格、`+`、`%`、NFC/NFD 均为普通字符。exact
    模式 `limit` 缺省为 100；显式值必须是可表示 `usize` 的 JSON 无符号整数，
    严格 1..=1000 且**不 clamp**（0/1001 为 item-local `bad_request`，
    message 与 #143 一致；负数含 `-1` 为 item-local `bad_request`，message
    `limit -1 must be between 1 and 1000; values are not clamped for
    exact_path`；超过 `usize` 的整数（如 `18446744073709551616`）、浮点、
    字符串、bool、数组、对象、null 均 item-local `bad_request`，不吞前后
    items、不回落 legacy）。JSON 语法错误或超出 JSON/f64 数字范围的数字仍是
    请求级 400。缺 `exact_path` 的旧 refs item 保持旧 `Option<usize>` schema：
    缺省/null 按默认 100 clamp，`limit=-1`/非整数/溢出仍在读取任何 item 前
    请求级 400；不接受 `offset`，与 `exact_path`
    同时出现（字段存在，含 null）为 item-local `bad_request`（message
    `offset is not supported with exact_path; use limit and the exact_path
    cursor`）；缺 `exact_path` 的 `offset` 仍是旧请求级 400 未知字段；
    `cursor` 仅在带 `exact_path` 时有意义（见下条 #267；缺 `exact_path`
    仍是旧请求级 400 未知字段）。继承 top-level 固定
    `snapshot_id` 精确 pin（错 pin 为批级 `409 snapshot_mismatch`，不
    fallback/repin/重建）。合法 item 的 `data` 与同 pin 直接
    `GET /api/v1/refs?snapshot_id=...&symbol_id=...&limit=...&origin=...&exact_path=...`
    响应逐字段一致（含 `exact_path`/`origin`/`limit`/`references`/
    `next_cursor`/`terminal`/`complete`/`evidence_budget_reached`/
    `evidence_complete`/`response_bytes`/`partial_reason`/`work`，无
    `next_offset`）；`terminal`/`complete` 只描述 occurrence 枚举与响应字节
    预算终止，`evidence_complete` 只描述本次实际返回行的证据完整性（真实
    partial 可同时 `terminal=true`/`complete=true` 与
    `evidence_budget_reached=true`/`evidence_complete=false`；page budget
    延迟完整行时首页可 `terminal=false`/`complete=false` 且
    `evidence_complete=true`）。`next_cursor` 是 #143 的 v2 exact_path cursor，
    绑定 snapshot/symbol/origin/exact_path；续页既可走既有
    `GET /api/v1/refs?...&exact_path=...&cursor=...`，也可由 #267 在同一固定
    快照 context 的 `exact_path` refs item 显式携带该 token（见下条）；
    v1/v2 双向不兼容且跨 path/origin/symbol 为 400、跨 pin 为 409。路径缺失/无命中是完整空
    （`references=[]`、`terminal=true`、`complete=true`、`work.posting_rows=0`），
    不读工作区/HEAD/CURRENT。旧固定 generation 缺默认
    `ref_occurrence_keys` 或显式 origin `ref_origin_occurrence_keys` 表/marker
    时，该 item 为 item-local typed `code="refs_exact_path_unavailable"`、
    `retryable=false`（message 与 #143 一致，含缺失表名与 rebuild fresh
    snapshot/new output directory 指引，绝不返回空成功/不隐式重建/写入/
    回退），前后合法 items（含旧 refs item 与 file item）保持顺序与结果；
    `docs/api/schemas/context-item-error.schema.json` 闭集已加入该 code。
    单 item 失败不摧毁前后合法项：所有校验/不可用/过大错误按 item 隔离；
    exact item 的 `data` 与原 refs item 共用既有 8 MiB 实际源码读取 work
    预算、5 s batch deadline、2 MiB 累计输出响应预算和 256 KiB 单项字节上限
    （不绕过、不扩大）；读取触发 work 预算或累计输出预算时沿用 typed
    `batch_limit_exceeded`/后续 `not processed` 结算，此前成功项不丢，
    `refs_items_ok` 照常计数。请求级 16 items/256 KiB body 上限不变。
    兼容样例（省略 `exact_path` 的旧 item 保持原样）：
    `{"kind":"refs","symbol_id":42,"limit":100,"origin":"l1","exact_path":"src/a.c"}`。
    MCP `openxref_context` 已由 #152 薄适配 `exact_path`（见 §12），并由 #269
    薄适配下条 #267 显式 v2 `cursor`（仅 exact_path refs item 允许原始 cursor
    原样转发单次 POST；无 exact_path 的 legacy refs 任意 cursor 本地 typed
    400 零请求；不新增工具、不自动续页/预发 GET/重试/repin）；HTTP 契约扩展
    见下条。
  - **可选显式 v2 `cursor`（#267，仅 exact_path refs item）**：JSON 字段
    `cursor` 按原始字段存在性检查，只允许出现在带 `exact_path` 的 refs item；
    缺 `exact_path` 时任何出现的 `cursor`（含 `null`/非字符串）仍是请求级
    400 未知字段（不读取任何 item，与旧 legacy refs cursor 拒绝一致）。
    带 `exact_path` 且省略 `cursor` 时首屏请求/响应/行为逐字段不变；显式
    `cursor` 必须存在为 JSON 字符串，原样（不 trim、不做任何归一化）传给
    `refs_exact_path_page_in` 复用 #143 v2 exact_path cursor 解码与 keyset
    resume/pin/symbol/origin/path ownership/canonical cursor；合法 token 只能
    是同一 loaded snapshot、同一 symbol_id、同一 origin（含 nullable）、同一
    字面 exact_path 之前返回的 `refs1:` v2 token，后续 item 的 `limit` 按既有
    GET v2 严格 1..=1000 且不 clamp（可变页大小、缺省 100）。`null`/数字/
    bool/数组/对象为 item-local typed `bad_request`
    (`cursor must be a string when provided; null or non-string values are not
    accepted`)；空串/空白/padded/非法 hex/payload/v1 token/oversize payload
    路径（>4096）与跨 path/origin/symbol 为 item-local `bad_request`（message
    与同参 GET 逐字一致：`invalid cursor` / `invalid cursor payload` /
    `cursor is not an exact_path cursor...` / `invalid cursor path` /
    `invalid cursor exact_path` / `cursor does not belong...` /
    `cursor exact_path does not match...`）；跨 loaded snapshot 的 token 为
    item-local `code="snapshot_mismatch"`（与 GET 409 message 一致），绝不
    当首屏/空命中、trim 或自动 re-pin；顶层错 pin 仍在任何 item 之前批级
    `409 snapshot_mismatch` 优先。`exact_path` + `offset`（字段存在即拒）仍
    为既有 item-local `bad_request`（`offset` 校验优先于 limit/cursor 解码）；
    exact 模式 `limit` 校验不变，legacy `limit` 请求级校验不变。cursor 页
    `data` 与同 pin 直接 `GET /api/v1/refs?...&exact_path=...&cursor=...` 响应
    逐字段一致；与 GET 共用同一 SQLite keyset 查询/响应 renderer、每项内源
    码读取缓存/再次读取计费、整批 8 MiB `request_work_bytes`、2 MiB
    `response_bytes`、5 s batch deadline 与 16 items 上限，cursor 不绕过任何
    预算且单 item cursor 失败只产生该 item typed error/保留合法 sibling，
    `work`/`response_bytes`/skipped 结算规则不变。无 server cursor session、
    无后台续读、无自动追页、无额外 GET、无跨 snapshot 切换；#269 仅在既有
    第 22 个 MCP `openxref_context` 工具内薄适配该 exact_path refs cursor
    （不新增工具，仍一次 POST，见 §12）。原始字段 presence/合法输入
    schema 见 `context-request.schema.json`：`refsItem` 声明 raw `cursor`
    属性，仅当 `exact_path` 在场时允许任意 raw JSON，否则 condition 拒绝
    任何 present cursor。
- `relationships`（#128）：字段仅 `symbol_id`（必填）、`direction`（必填
  `incoming`/`outgoing`）、可选 `origin`、可选 `limit`（默认 20、硬上限 100，
  与单条 `GET /api/v1/relationships` 一致；不 clamp，0/101 为 item
  `bad_request`），不接受 `offset`/`cursor`/`page_token` 等未知字段（请求解析
  阶段 400，不读取任何 item）。复用同一个已加载 `Searcher`/快照与
  `Searcher::relationships_one_hop`：`data` 与同 snapshot 直接
  `GET /api/v1/relationships?snapshot_id=...&symbol_id=...&direction=...&origin=...&limit=...`
  响应逐字段一致（`snapshot_id`/`symbol_id`/`direction`/`origin`/`limit`/
  `edges[]`/`truncated`），原样保留 producer raw `source_symbol`/
  `target_symbol`、endpoints、`source_file_id`、可为 `null` 的 `source_file` 与
  四个 SCIP flags（`is_reference`/`is_implementation`/`is_type_definition`/
  `is_definition`），按 `relationship_id` 升序；`truncated=true` 表示已知还有
  更多且本页最多 `limit` 条（无续页/总数推断），空结果为 `edges=[]` +
  `truncated=false` 成功，不把截断/错误当空。**不做**图遍历、callers/callees
  推断、位置伪造、重排或 origin 合并。
  - item 错误隔离且不污染 sibling：不存在 symbol → `not_found`；非法/空
    direction → `bad_request`；limit 0/101 → `bad_request`；旧 format-22
    快照缺少复合 origin 索引（显式 `origin` 且 outgoing/incoming 对应
    `idx_relationships_source_origin`/`idx_relationships_target_origin` 缺失）
    → `code="relationship_origin_index_missing"`、`retryable=false`，message
    含缺失索引名、`fresh index` 与 `re-import SCIP` 指引（不回退逐行过滤/空
    成功/CURRENT）；错误项不含 `data`，后续合法项照常处理。
  - **不读取源码 / 不虚报 work**：`relationships` item 只读已存关系证据，不读
    文件、不增加 `work.file_bytes_read`，也不占 8 MiB 实际 source 读取预算；
    其完整 `data` 仍进入批次 2 MiB `MAX_CONTEXT_RESPONSE_BYTES` 累计输出预算与
    batch deadline（密集/大字段结果超限时该 item 返回 typed
    `batch_limit_exceeded`（`limit.kind="response_bytes"`）且无 `data`，后续
    items 按既有 `not processed` 契约结算；每个 item 仍受单跳 `limit<=100`
    限制，不能借批处理放大单条上限）。
- `search`（#263 HTTP `POST /api/v1/context`；#264 既有 MCP 工具薄适配见 §12；#311 仅 HTTP 增加显式 `mount`）：字段为 `q`
  （必填字符串）、可选 `limit`（默认 100、硬上限 200，严格 `1..=200`
  **不 clamp**）以及 #311 可选 omitted-only 字面字符串 `mount`；`mount` 显式
  JSON null/数字/bool/数组/对象或 `snapshot_id`/`root`/`offset`/`cursor`/
  `pin` 等未知字段均为请求级闭集结构错误 400（`mount` 只有省略或 JSON string
  两种合法结构，不把 null 当 absent），不读取任何 item，不新增 kind（仍八种）/
  work counter/endpoint/capability/独立搜索算法。**`mount` 缺省**时原 #263
  item/request/data 闭集 8 字段、schema/排序/limit/offset=0/错误优先级与预算
  行为逐字段不变，不新增 scope 默认字段；继承整个 batch 的 top-level exact
  pin（错 pin 批级 409，不 fallback/repin），固定首屏 `offset=0`，复用已验
  `parse_query` / `search_with_checkpoint_and_budget` /
  `full_search_json_with_deadline_cancel_and_budget`（GET search 传
  `None`，语义/生产参数/响应完全不变）与既有 UTF-16/byte coordinate render；
  合法项 `data` 与同 pin 直接
  `GET /api/v1/search?snapshot_id=...&q=...&limit=...&offset=0` 首屏逐字段
  一致（`snapshot_id`/`hits[]`/`next_offset`/`complete`/`truncated`/
  `candidate_files`/`scanned_files`/`full_scan`，含 Unicode UTF-16 与
  byte ranges）；后续页仍由已有 GET explicit pin/offset 完成，绝不自动续页。
  **显式 `mount`（#311 HTTP；#312 仅在既有 MCP `openxref_context` 薄适配，
  Web/CLI 不变）**：present 字符串原字面
  进入 item（不 trim、不做一次/二次 percent 解码、不 Unicode NFC/NFD 归一化、
  不改大小写、不当 project name/glob/子目录或正则），含空串/非规范/Unicode/
  空格/`+`/`%2B`/字面 `%` 均保留原字节。复用 #272
  `search_in_mount_with_checkpoint_and_budget_and_scope`（与 #309 同一 evaluator
  与已解析 catalog scope；candidate owning 过滤先于排序/过滤/内容读取/匹配/
  limit，不全局搜索再后置过滤、不重复 evaluator、不额外 GET、不跨 item 缓存）
  和同一 `ContextWorkBudget`，成功 `data` 为闭集 9 字段（原 8 字段 +
  evaluator-resolved canonical `mount` 证据，绝不回显请求或按 hits 猜 scope）；
  与同 pin/同 mount/同 q/同 limit、固定 `offset=0` 的
  `GET /api/v1/search?scope_evidence=1&...` 逐字段等价（无共享预算触发时），
  空命中/partial/`next_offset`/regex/短 literal full-scan/Unicode superset 同语义；
  首屏续页仍只能走原显式 GET `scope_evidence=1` + pin/mount/offset，绝不自动
  续页。**实际错误优先级**：外层请求闭集结构错误 400（零 item work）→ batch
  top-level exact pin 错配 409 `snapshot_mismatch`（先于任何 item mount/
  business）→ 既有 batch deadline 入口检查（已过期先报 `batch_deadline_exceeded`、
  零读取）→ item-local 严格 `limit` 0/>200 `bad_request` → 显式 mount
  selector/catalog/selection 语义：空/非规范 mount 400 `bad_request`、未知/
  不在捕获 `selected_mounts` 的 mount 404 `not_found`、legacy/无 catalog 409
  `mount_search_catalog_unavailable`、畸形/不支持 catalog 409
  `mount_search_catalog_unsupported`（均在候选源码读取之前，保留合法 sibling
  且不污染顶层 `complete`）→ 既有 q business 校验（空/仅 filter/`sym:`/非法
  regex 为 item-local 400）→ 实际源读取期间的共享预算/期限错误；未带 mount
  的旧 item 保持既有 limit/q 顺序，不改无关契约。`context-item-error.schema.json`
  闭集新增上述两个 409 mount code，错误对象仍 `retryable=false`、无 `data`。
  **共享预算守恒**：候选验证扫描（`search.rs`）与命中后 coordinate render
  文本读取（shared core）两处真实 source read 都经同一 `ContextWorkBudget`
  `SearchReadBudget` hook 在读取前按长度做 deadline + 8 MiB 准入、读取后按
  实际字节计费并计入 `work.file_bytes_read`；no-hit/Unicode superset/短 literal
  full-scan/regex 同样按实际读取 source 计费，绝不把 metadata/graph/response
  output bytes 当源码；只读取/计费所选 mount 的候选与命中源码，不读取其它
  mount 源码，不把其它 mount 候选源码计入预算；item 内 render 路径缓存命中不
  重读，跨 item 不共享缓存。达到精确 8 MiB 边界后零-source 合法 sibling
  （如 relationships/relationship_neighborhood）仍可成功；下一个正读取返回
  typed `batch_limit_exceeded`（`limit.kind="request_work_bytes"`）且无 `data`，
  后续项按既有 not processed skipped 结算；完整 data 仍受共享 2 MiB response
  字节/16 items/5 s deadline 限制，不截断假成功。`work.search_items_ok` 保持
  既有语义（成功 search item 数，混合 batch 中 scoped/unscoped 均计入，无新
  counter）；响应 schema `context-response.schema.json` 的 kind=search 分支为
  严格互斥 `oneOf`：旧闭集 8 字段 `search-response.schema.json`（无 mount）或
  新闭集 9 字段 `search-scope-response.schema.json`（需合法 canonical mount），
  缺 evidence/错误 mount 的旧 8 字段响应不能被当 scoped 成功。
  与旧 GET 的显式边界差异（旧 GET 不改）：旧 GET 对 `limit` 仍
  `clamp(1..=200)`（0→1、>200→200），context `search` 严格拒绝 0/>200 为
  item-local typed `bad_request`（不 clamp）；旧 GET 的空 q/仅 filter/
  `sym:`/非法 regex 查询返回顶层 400 `bad_request`，context 将其作为
  item-local typed `bad_request`（保留 sibling，不污染顶层 `complete`）；
  非整数/负数/溢出 `limit` 仍是请求级 400（在任何 item 读取前）。成功
  data 使用共享闭集 `docs/api/schemas/search-response.schema.json`；
  `work.search_items_ok` 为该批成功 `search` item 数（旧四 kind 计数不变）。
  MCP 既有 `openxref_context` 由 #264 在原有工具内薄适配 `search`；#270 的
  `symbol_location` item 已由 #274 作为第六分支加入同一 MCP 本地闭集 schema
  （22 工具不变、仍单次 POST）：required signed i64 JSON integer `symbol_id`，
  禁止 item 级 snapshot/root/path/origin/offset/cursor/额外字段，本地结构错误
  typed 400 零请求；合法 i64 原值一次精确 JSON integer 转发（不 clamp/
  stringify/round，含 0/负数/>2^53/unknown positive），服务端 item-local
  错误/兄弟隔离/预算/结果原样透传；不做独立 GET 回退或本地位置/预算计算。
  **共享预算关键验收**：search 候选扫描会对每个候选文件真实读取 content
  pack、命中后又为 coordinate render 再读文本；`search` item 在每次真实读取
  **之前**经同一 `ContextWorkBudget` hook 做 deadline + 剩余 8 MiB
  `request_work_bytes` 准入检查，读取成功后按实际字节数计入，候选验证读取
  与 coordinate render 读取（item 内按路径缓存，命中不重复读/计费）都计入
  `work.file_bytes_read`、打开同一 `limit_status`/typed item error/后续
  skipped 结算；多个 item 共用同一计数与固定 5 s batch deadline，不重置
  5 s、不启动独立 search deadline、不绕过 2 MiB 响应预算，也不先无界扫描
  再按输出计费。预算/期限命中时该 item 返回 typed
  `batch_limit_exceeded`（`limit.kind="request_work_bytes"`）或
  `batch_deadline_exceeded` 且**无 `data`**，绝不返回伪 `complete` 或悄悄
  截断成功数据；此前成功项保留。旧 GET `/api/v1/search` 请求/响应/状态码与
  limit clamp 契约保持不变；HTTP 契约本身不变。MCP 既有
  `openxref_context` 已由 #264 薄适配此 `search` item（见 §12，仍为同一工具/
  二十二工具总数，不新增独立工具或路由）：本地 schema 增加第五个 `search`
  分支（必填字符串 `q`、可选严格整数 `limit` 1..=200 默认 100 不 clamp；不接受
  item 级 `snapshot_id`/`root`/`offset`/`cursor`/额外字段），合法结构原样随整个
  batch 经唯一一次 `POST /api/v1/context` 转发，错 pin/预算/partial/
  `next_offset`/item-local 错误/结果 shape 仍以 HTTP 为唯一 source of truth；
  不做自动续页/重试/独立 GET search fallback。
- `symbol_location`（#270 HTTP `POST /api/v1/context`；#274 既有 MCP `openxref_context` 第六分支薄适配）：字段
  **只有**必填 `symbol_id`（JSON 整数，有符号 i64 wire 值）与 `kind`；禁止
  item 内 `snapshot_id`/`root`/`path`/`origin`/`offset`/`cursor`/任何额外字段
  （请求解析阶段 400，不读取/处理任何 item）；缺 `symbol_id`、非整数（字符串/
  bool/null/数组/对象/`1.0`/`1.5`/指数词法）或超出 i64 范围同样是请求级 400
  （no item work）。合法 i64 `<=0`（`0`/负数/`i64::MIN`）进入 item 后为
  item-local typed `bad_request`（`retryable=false`，无 `data`）；未知正整数
  identity 为 item-local typed `not_found`（`retryable=false`，无 `data`）；
  已存在于固定快照但无本地可读位置（orphan/external/无行/全坏行）为**成功
  独立状态** `ok:true` + `data.status="no_readable_location"` 且**无 `location`
  字段**（绝不伪造 null/空 location）；候选位置行超过硬上限 4096（第 4097 行且
  无更早有效 definition）保留为 item-local typed
  `code="symbol_location_limit_exceeded"`（`retryable=false`，无 `data`，绝不
  fallback 成 `no_readable_location`/404/空成功/internal）。继承 batch 顶层
  exact `snapshot_id` pin；顶层错 pin 仍在任何 item 工作前批级 409
  `snapshot_mismatch` 优先（包括同批 `symbol_id<=0`/unknown）。复用从 #105
  `GET /api/v1/symbols/location` 提取的同一薄查询/render helper（#104
  `Searcher::symbol_location_by_id_with_budget` / `query_symbol_location_json`），
  固定 pin/选择顺序/原始 stored `role`/0-based UTF-8 byte `start_byte`/
  `end_byte` 与 1-based line/byte-column `line`/`col`/`end_line`/`end_col`
  与 GET 同 pin 逐字段相等（绝不把 raw coordinates 当 UTF-16，不另扫其它
  symbols，不读工作树/活文件，不重算坐标）；合法 item 的 `data` 复用共享闭集
  `docs/api/schemas/symbol-location-response.schema.json`（#233 的
  located/no_readable_location 两形状），GET `/api/v1/symbols/location`
  既有请求/响应/状态码/HEAD/capabilities 语义完全不变。查询只读固定快照；
  #104 为验证候选 raw 坐标会真实遍历固定快照内容建立每文件 line-start
  index（每次 item 查询内缓存、不跨 item 共享），因此 context item 通过共享
  `SearchReadBudget` 复用同一 `ContextWorkBudget`：每个实际新建 line-index 的
  内容扫描**前**按文件长度做 deadline + 8 MiB source-work admission，成功扫描
  **后**按实际字节计入 `work.file_bytes_read`/`request_work_bytes`；同一 item
  内已缓存 line-index 不重复计费；unknown identity、合法 <=0/空 role/无 location
  rows 等在内容扫描前即被拒绝或无候选项的路径不虚增字节，但**计费取决于实际扫描
  而非最终结果状态**：候选触发真实新建 line-index 扫描后即使因坐标/缓存校验失败
  最终返回 `no_readable_location`，实际扫描字节仍照常计入 `file_bytes_read`；候选
  之间与 item 入/出均检查共享 5 s cooperative batch deadline
  （已有有界 SQL，不重造引擎）。预算耗尽/过期返回 typed
  `batch_limit_exceeded`（`limit.kind="request_work_bytes"`，`used` 为已读
  字节）/`batch_deadline_exceeded` 且无 `data`、后续 skipped，绝不伪装成
  `no_readable_location`/internal/`symbol_location_limit_exceeded`；完整
  `data` 进入共享 2 MiB 累计输出预算与真实 `response_bytes` 结算；普通 GET
  `/api/v1/symbols/location` 不传 hook，保持既有结果/无新增限制。新增
  per-kind `work.symbol_location_items_ok` 仅为 additive 计数：仅允许未知字段
  的宽容客户端可忽略该新字段；严格使用旧闭集 `context-response.schema.json`
  （`work` 为 `additionalProperties:false`）的消费者必须随服务端同步新版
  schema，即使批次只包含旧 kind 也必须看到该字段（旧 MCP/archive 响应不被新
  服务端解析器改写；旧 mock/archive 缺该字段仍可由 MCP 薄适配透传），旧五
  kind 计数/`file`/`xref`/`refs`/`relationships`/`search` 行为不变。
  `/api/v1/capabilities` 不新增字段/feature，不扩大 discovery 范围。#274 在既有 MCP `openxref_context` 工具中薄映射本
  item 为第六个闭集分支：本地 required signed i64 JSON integer `symbol_id`；
  missing/non-integer/float/1.0/exponent/out-of-i64/string/bool/null/array/
  object/wrong type 及 item-level snapshot_id/root/path/origin/offset/cursor/
  额外字段均为本地 typed 400 bad_request 且零 backend 请求；合法 signed i64
  （含 0/负数/i64::MIN/i64::MAX/>2^53/未知正整数）保持 JSON integer 原值随
  唯一一次 POST 转发，绝不 clamp/字符串化/舍入；`exact_path` refs
  raw-forwarding 分支同样接受同批 `symbol_location` sibling；server 返回的
  item-local errors/兄弟项/partial/limits/work/response_bytes/structuredContent
  与直接 POST 逐字段一致，MCP 不独立计算位置/预算、不自动 fetch/repin/
  preflight/额外 GET/重试/拆批、不吞 typed errors 或伪造成功；工具总数仍 22、
  旧五 kind/调用/响应兼容，无新 capability/tool。
- `relationship_neighborhood`（#304 HTTP `POST /api/v1/context` 第七种 item；
  #306 既有 MCP `openxref_context` 适配器薄映射同形状第七分支，见 §12）：闭集字段仅 required
  `symbol_id`（严格 JSON i64 wire 整数，不经浮点/舍入；缺失/非整数/`1.0`/
  指数/超 i64/错型为请求级 400 无 item work；合法正值 `1..=i64::MAX` 进入
  item，合法 i64 `<=0` 为 item-local typed `bad_request` 保留 sibling）、
  required 原始非空字符串 `origin`（不 trim/大小写/Unicode 归一化，绝不跨
  origin 或回落 CURRENT；缺失/null/非字符串请求级 400；空串或含 NUL 为
  item-local `bad_request`；未知非空 origin 为完整 root-only 200 成功，
  不是空/partial 错误）、required 字符串 `direction`（合法字面
  `incoming`/`outgoing`；缺失/非字符串请求级 400；非法/空字符串 item-local
  `bad_request`），以及 optional 严格 JSON 无符号整数 `depth`（1..=2 默认 1）、
  `max_nodes`（1..=64 默认 64）、`max_edges`（1..=100 默认 100）、
  `max_output_bytes`（1..=262144 默认 262144）；省略选项使用库默认，显式
  null/负数/浮点/字符串/bool/超 usize 均为请求级 400，合法 wire 整数 0/>max
  为 item-local `bad_request`（不 clamp），item 内 `snapshot_id`/pin/`root`/
  `cursor`/graph control/任何额外字段均为请求级 400；未知字段/结构错误在任何
  item 读取前整批 400。继承 batch 顶层 exact snapshot pin：顶层错 pin
  在任何 item 工作前批级 409 `snapshot_mismatch`（含同批语义非法 item），
  不回落 CURRENT。复用同一个已加载 `Searcher` 与 #282
  `Searcher::relationship_neighborhood` evaluator 及 #293
  `relationship_neighborhood_json` 13 字段投影（不做第二套 BFS/图遍历、不
  扩大默认深度/权限、不新增 context session/cursor/自动分页）：合法项 `data`
  与同 pin 直接 `GET /api/v1/symbols/relationship-neighborhood?...` 响应逐字段
  一致（`snapshot_id`/`root_symbol_id`/`origin`/`direction`/`depth`/
  `max_nodes`/`max_edges`/`max_output_bytes`/`nodes[]`/`edges[]`/`output_bytes`/
  `partial`/`work`），保留原样 raw flags/source file/深度/BFS discovery 顺序/
  平行边/self-loop/cycle/精确 compact UTF-8 `output_bytes`；错误隔离保持
  #293 映射：未知正 symbol → item-local 404 `not_found`；旧 format-22 缺
  outgoing/incoming 复合 origin 索引 → item-local 409
  `relationship_origin_index_missing`（保留 fresh index/re-import 指引，不
  回退空成功/慢扫描）；`max_output_bytes` 小于 root-only 最小投影 →
  item-local 400 `bad_request`；其他 #293 typed 错误原样映射为 item-local
  error 且保留合法 sibling。原始邻域只读已有 SQLite 关系元数据，不读取源码
  内容/工作树文件，不增加 `work.file_bytes_read`（source work 0；output bytes
  绝不当 source read）；完整 `data` 仍进入共享 2 MiB `MAX_CONTEXT_RESPONSE_BYTES`
  累计输出预算，完整序列化后超剩余预算的 item 返回既有 typed
  `batch_limit_exceeded`（`limit.kind="response_bytes"`）且无 `data`（绝不截断
  成假成功），后续 items 按既有 `not processed` 契约结算，此前合法 sibling
  保留；单 item graph `max_output_bytes` 上限与 batch 响应上限同时生效。共享
  5 s batch deadline 沿既有 item 入/出检查（不宣称未实现的细粒度取消），过期
  后不返回越界 data/不继续无界工作。新增 additive per-kind
  `work.relationship_neighborhood_items_ok` 计数**对所有 200 HTTP 批次响应出现**
  （即使请求只含旧 `file` 等 kind 也返回 `0`）；仅允许未知字段的宽容客户端可
  忽略该字段，严格使用 #304 前闭集 `context-response.schema.json` 的消费者须
  同步更新本地 schema 版本（因为 `work.additionalProperties=false` 会拒绝
  新字段，即使请求只含旧 kind）；旧 MCP/archive 响应缺该字段仍可由 MCP 薄
  适配透传。`/api/v1/capabilities` 与既有接口/旧 item 语义不变，MCP
  inventory 仍 27 工具不变、`openxref_context` 新增第七个薄适配分支（#306，
  见 §12），无新 tool/capability。
- `symbol_details`（#307 HTTP `POST /api/v1/context` 第八种 item；#308
  既有 MCP `openxref_context` 薄映射同形状第八分支，仍 27 工具/原始
  discovery 顺序不变，见 §12）：闭集字段仅
  required `kind` 与 exact signed i64 JSON integer `symbol_id`（wire 整数
  `-9223372036854775808..=9223372036854775807`，`>2^53` 精确保真；缺失/
  非整数/`1.0`/指数/超 i64/字符串/bool/null/数组/对象/错型为请求级 400 无
  item work；合法 i64 `<=0` 进入 item 为 item-local typed `bad_request`
  保留 sibling），以及 optional omitted-only 严格 JSON 无符号整数
  `location_limit`（业务 1..=100 默认 20）、`max_output_bytes`
  （1..=262144 默认 262144）、`max_source_read_bytes`
  （1..=67108864 默认 8388608）；省略使用库/HTTP 默认值，显式 null/负数/
  浮点/`1.0`/指数/字符串/bool/数组/对象/超 usize 均为请求级 400，合法 wire
  整数 0/>max 为 item-local typed `bad_request`（不 clamp），item 内
  `snapshot_id`/pin/`root`/`path`/`origin`/`cursor`/任何额外字段均为请求级
  400 在任何 item 工作前整批拒绝。继承 batch 顶层 exact snapshot pin：
  顶层错 pin 在任何 item 工作前批级 409 `snapshot_mismatch`（含同批语义
  非法 item），不回落 CURRENT。复用同一个已加载 `Searcher` 与 #284
  `Searcher::symbol_details_with_budget` 和 #286 闭集 24 字段
  `symbol_details_json` 投影（不另做 location/坐标/预算引擎，不新增 cursor/
  自动分页/session）：合法项 `data` 与同 pin 直接
  `GET /api/v1/symbols/details?snapshot_id=...&symbol_id=...&...` 响应逐字段
  一致（raw metadata/null、严格升序 raw `locations[]` 的 role/origin/
  confidence 与 raw 0-based half-open UTF-8 byte 偏移、1-based byte line/col、
  `locations_status`、nullable `partial`、`work`、精确 compact UTF-8
  `output_bytes` 与有效 options 回显）。错误隔离复用 #286 映射：unknown
  正 symbol → item-local 404 `not_found`；metadata-only 投影大于
  `max_output_bytes` → item-local 500
  `symbol_details_output_byte_budget_too_small`（绝不截断）；非法业务
  options/`symbol_id<=0` → item-local 400 `bad_request`；其他内部错误保持
  脱敏 item-local error 且保留合法 sibling。共享 source work 精确计账：
  每个 item 内层 `max_source_read_bytes` 先在新建 line-index 扫描前检查，
  返回成功 item 的 `partial.reason="source_read_budget"`（不吞 sibling）；
  外层 batch 8 MiB `ContextWorkBudget` 通过同一 `SearchReadBudget` hook 在
  实际 pinned content 新建 line-index 扫描**前**准入、扫描**后**按真实字节
  计入 `work.file_bytes_read`（request_work_bytes）；同一 item 同文件
  line-index cache 命中不重复读/计费，跨 item 不共享假 cache 各自重扫计费；
  已触发真实扫描但随后坐标校验失败并最终 `no_readable_location` 的 invalid
  candidate 仍计实际扫描字节；unknown id、no stored locations、metadata/
  option 过早拒绝与纯 cheap reject 为 0 字节。内层 item cap 绝不能被用来
  绕过外层 batch 8 MiB（大 item cap 在 batch 只剩少量额度时仍被外层准入
  拒绝）；外层 `request_work_bytes` 耗尽或 5 s batch deadline 过期返回
  typed `batch_limit_exceeded`/`batch_deadline_exceeded` item error（无
  `data`，后续 skipped，保留此前合法 sibling），绝不伪装成 item 的
  `partial.reason=source_read_budget`/成功或静默截断；完整 `data` 仍进入
  共享 2 MiB `MAX_CONTEXT_RESPONSE_BYTES` 累计输出预算与真实
  `response_bytes` 结算。新增 additive per-kind
  `work.symbol_details_items_ok` 计数**对所有 200 HTTP 批次响应出现**（即使
  请求只含旧 kind 也返回 `0`）；宽容允许未知字段的客户端可忽略，严格使用
  #307 前闭集 `context-response.schema.json`（`work.additionalProperties=
  false`）的消费者必须同步新版 schema；旧 MCP/archive 响应缺该字段仍可由
  既有 MCP 薄适配对旧 kind 请求原样透传；#308 将其加入既有 MCP
  `openxref_context` 为第八分支（本地闭集结构校验、单次 POST 原值转发、
  仍 27 工具/无新 tool/capability；请求/响应含该 kind 而旧响应缺
  `symbol_details_items_ok` 时 fail-closed typed internal）。
- **合并计账（refs 不绕开批次预算）**：`refs` item 为计算 UTF-16 坐标实际
  读取的每个源文件（按 item 内路径缓存，命中不重复读取/计费）都进入与
  `file`/`xref` 相同的 8 MiB `MAX_CONTEXT_WORK_FILE_BYTES` 批次实际源码读取
  预算和 5 s batch deadline，计入 `work.file_bytes_read`；不同 `refs` item
  各自重新读取并计费。若读取触发 work 预算，该 item 返回 typed
  `batch_limit_exceeded`（`limit.kind="request_work_bytes"`，不含 `data`），
  后续 item 按序短路；触发该 item 在失败前已实际读取的字节仍计入
  `file_bytes_read`/`limit.used`。`refs` item 完整 `data`（含其 `work` 计数）
  同样计入批次 2 MiB `MAX_CONTEXT_RESPONSE_BYTES` 累计输出字节；多个 refs
  items 触发累计输出预算时该 item 返回 typed `batch_limit_exceeded`
  （`limit.kind="response_bytes"`），后续 item 变为 typed `not processed`。
  refs 单页自身的 row/target/evidence/byte 预算 partial 保留在成功 item 的
  `data` 中；单个 refs item 本身超过 refs 单项/页面字节硬上限时作为独立
  item error `response_too_large` 隔离，不伪装成空成功。
- 响应 `items[]` 与输入顺序/长度一致：成功项为
  `{"index":0,"kind":"file","ok":true,"data":{...GET file/xref JSON...}}`；
  失败项为 `{"index":1,"kind":"file","ok":false,"error":{...}}`，
  绝不把失败值成空 `lines`/空 `targets` 的成功项。单项失败不阻止后续项。
  item error 对象使用独立闭集 schema
  `docs/api/schemas/context-item-error.schema.json`（含 `code`、`retryable` 与
  可选 `limit:{kind,limit,used}`，支持 `batch_limit_exceeded` /
  `batch_deadline_exceeded`），不改变顶层 `error.schema.json`（后者只新增
  `unsupported_media_type` 允许 code，不包含 batch item code）。
- **固定 per-batch deadline**：`CONTEXT_BATCH_DEADLINE_MS=5000` 从批次开始
  计起，在 item 边界以及每次实际源码读取前后、target/location 循环内做协作式
  检查（不声称能中断正在执行的单次 read 系统调用）。超时仍返回 **HTTP 200
  typed partial**：已完成 item 保持顺序与结果，未执行或超时 item 返回
  `code="batch_deadline_exceeded"`、`retryable=true`、`limit={"kind":"deadline",
  "limit":5000,"used":elapsed_ms}`；顶层 `complete=false`、`partial_reason` 非空、
  `limit_status={"hit":true,"kind":"deadline","limit":5000,"used":elapsed_ms}`。
- 累计预算：`MAX_CONTEXT_WORK_FILE_BYTES=8 MiB` 是整批**实际源码文件读取**
  的统一预算：`file` item 读取目标文件，`xref` item 读取输入文件以及解析
  跨文件 `location`/`definition` 坐标所需的每个目标文件，全部在真正
  `read_file` 之前按整文件长度检查同一批次余量，读取成功后按实际读取字节数
  计入 `work.file_bytes_read`。缓存口径：每个 item 独立一个按路径的缓存；
  `xref` item 的输入文件预置在该 item 缓存中，同一 item 内同一路径只实际
  读取/计费一次（缓存命中不计费），不同 item 重新读取并分别计费。预算不足时
  该 item 在读取前拒绝（此前该 item 已实际读取的字节仍计入 `file_bytes_read`
  和 `limit.used`），不返回部分 `data`，后续 item 按序返回 `not processed` 的
  `batch_limit_exceeded`。`MAX_CONTEXT_RESPONSE_BYTES=2 MiB`（item results 的
  JSON 字节和 + envelope 预留）达到预算时同样以 typed `batch_limit_exceeded`
  收尾。响应顶层 `complete=false`、`partial_reason` 非空，并给出机器可读：
  `limit_status: {"hit":true,"kind":"response_bytes"|"request_work_bytes"|"deadline","limit":N,"used":M}`
  （未命中时 `hit=false` 且其余为 null；`response_bytes` 限额的 `used` 是限额
  前已用 item 字节，`request_work_bytes` 的 `used` 是实际读取字节，`deadline`
  的 `used` 是已用毫秒）。`work.file_bytes_read` 只统计实际完成的源码读取
  字节，不把因预算不足而拒绝的读取或缓存命中计入。
- **计账口径**：`successful_items` + `failed_items` + `skipped_items` 必须等于
  `items_requested`；`items_processed = successful_items + failed_items`（真正
  尝试执行的 item 数），限额命中后未尝试的 item 计入 `skipped_items` 并仍返回
  有序 typed error 项。`failed_items` 覆盖所有已尝试的 item 级错误（point error、
  work/output 限额中止、deadline）；输出限额拒绝的 item 和所有 skipped item 的
  真实响应字节也计入预算。顶层 `response_bytes` 等于最终响应 JSON 的实际字节数
  （含 envelope、items 及 skipped item 错误项）。除请求级 Content-Type/body/
  item 数超限外，200 partial 不再被最终检查改写成 `413`。
- 顶层还包含 `schema_version=1`、`snapshot_id`、`response_bytes`、
  `work:{items_requested,items_processed,successful_items,failed_items,
  skipped_items,file_items_ok,xref_items_ok,refs_items_ok,
  relationships_items_ok,search_items_ok,symbol_location_items_ok,
  relationship_neighborhood_items_ok,symbol_details_items_ok,file_bytes_read,
  budget:{items,request_bytes,response_bytes,work_file_bytes,deadline_ms}}`；
  旧字段名称/含义与 `schema_version=1` 保持不变，`refs_items_ok`（#66）、
  `relationships_items_ok`（#128）、`search_items_ok`（#263）、
  `symbol_location_items_ok`（#270）、
  `relationship_neighborhood_items_ok`（#304）与
  `symbol_details_items_ok`（#307）为 additive 新增计数（对所有 200 批次
  响应出现：仅宽容允许未知字段的客户端可忽略；严格旧闭集 schema 消费者须
  同步新版 schema，即使批次只含旧 kind 也会因该字段被旧
  `work.additionalProperties=false` 拒绝），前五 kind 计数口径不变；
  `symbol_location` 与 `symbol_details` 实际新建 line-index 的固定快照内容
  扫描字节计入 `file_bytes_read`（unknown/早期拒绝/无候选/同 item cache hit
  等确实未执行内容扫描的路径不计；已扫描后才失败并最终
  `no_readable_location` 的 invalid candidate 仍计实际字节；跨 item 不共享
  cache）。
  `context-item-error.schema.json` 闭集新增
  `relationship_origin_index_missing`（#128）、
  `symbol_location_limit_exceeded`（#270，只由 symbol_location item 使用）与
  `symbol_details_output_byte_budget_too_small`（#307，只由 symbol_details
  item 使用），既有 `limit.kind`（`request_work_bytes`/`response_bytes`/
  `deadline`）不变。
  `/api/v1/capabilities` 暴露对应 limits（含 `context_body_read_timeout_ms`、
  `context_batch_deadline_ms`）与 `features.context_batch=true`、
  `features.context_relationships=true`；refs/relationships 限额复用
  `/api/v1/refs` 与 `/api/v1/relationships` 的 capabilities/文档口径。
- 具名限制：请求体/item 数/Content-Type 是请求级 4xx（415/413/400）；累计
  output/work/deadline 是 200 内可机器识别的 `limit_status` + item typed error；
  包含 file/xref/refs（含 #267 exact_path 显式 v2 cursor 单页续页）/
  relationships 第一页、#263 有界首屏 search（offset=0、strict limit
  默认 100/硬上限 200、无自动续页）、#270 单个已知 symbol identity 的
  symbol_location（复用 GET 语义、无其它 symbol 扫描/工作树读取/自动 GET）
  及 #304 单 origin 有界双跳原始关系邻域 relationship_neighborhood（复用
  #282/#293 GET 13 字段语义、零源码读取、无第二套图遍历/跨 origin/CURRENT
  回落/自动分页），以及 #307 固定快照单符号有界 symbol_details（复用
  #284/#286 GET 24 字段语义与共享 source work 精确计账、无第二套查询/坐标
  引擎/跨代回落/自动分页；#308 加入同一 MCP 工具为第八分支，仍 27 工具），
  不包含 graph 推理、自动翻页/连续续页
  engine、legacy refs cursor、边推断/跳转、AST/cursor/item 回页；MCP 适配器由 #132 单独
  以固定 `openxref_context` 工具包装此单一 POST 端点（见 §12；#264 在既有
  工具中薄适配 #263 search item，不新增独立 search tool 或路由；#270
  symbol_location 已由 #274 加入既有 MCP `openxref_context` 为第六分支；
  #304 relationship_neighborhood 由 #306 加入同一工具为第七分支；当前仍
  27 工具、无新 tool/capability，schema/本地校验/原值转发见 §12），
  HTTP 契约本身不新增其它 batch 或路由。
- **正式 machine-readable 契约（#183）**：`POST /api/v1/context` 已加入 OpenAPI
  3.1（第 7 条 path；原 6 条 path 未改），请求/HTTP 200 envelope/item wrapper
  分别见 `docs/api/schemas/context-request.schema.json`、
  `context-response.schema.json`；失败 item 继续原样复用未改动的
  `context-item-error.schema.json`。#183 初始 slice 只约束成功 item `data`
  为 JSON object；后续 #186 已让 `kind=file/xref` 复用共享
  `file-response.schema.json`/`xref-response.schema.json`，#187 已让
  `kind=refs` 复用共享 `refs-response.schema.json`，#189 已让
  `kind=relationships` 复用共享 `relationships-response.schema.json`，
  #263 新增有界 `kind=search` 并复用共享 `search-response.schema.json`，
  #270 新增有界 `kind=symbol_location` 并复用共享
  `symbol-location-response.schema.json`，#304 新增有界 HTTP item
  `kind=relationship_neighborhood`（#306 既有 MCP 薄适配同 item）并复用共享
  `relationship-neighborhood-response.schema.json`，#307 新增有界 HTTP item
  `kind=symbol_details`（#308 既有 MCP 薄适配同 item，八分支/27 工具）并复用共享
  `symbol-details-response.schema.json`（八种成功 data 静态切片；`work` 闭集
  新增 `search_items_ok`、`symbol_location_items_ok`、
  `relationship_neighborhood_items_ok` 与 `symbol_details_items_ok`；request
  schema 新增 `searchItem` 仅 `q`+严格 `limit`、`symbolLocationItem` 仅必填
  signed i64 `symbol_id`、`relationshipNeighborhoodItem` 必填
  `symbol_id`/`origin`/`direction` 及可选严格整数
  `depth`/`max_nodes`/`max_edges`/`max_output_bytes`，以及
  `symbolDetailsItem` 必填 `kind`/`symbol_id`、可选严格无符号整数
  `location_limit`/`max_output_bytes`/`max_source_read_bytes`；
  `context-item-error.schema.json` 新增
  `symbol_details_output_byte_budget_too_small`）；#267
  request schema 为
  `refsItem` 增加 raw `cursor` 属性并仅在 `exact_path` 在场时放宽原始
  JSON 值，无 `exact_path` 时条件拒绝任何 present cursor；跨字段算式
  （`items_requested`/partition、`items_processed`、`response_bytes` 实际字节、
  `index` 顺序、`used` 语义）、JSON wire 浮点整数词法、64-bit usize 范围、
  UTF-8 字节边界与 200 typed partial/detail 不转 HTTP 错误/不伪造 408/405
  的边界详见 `docs/api/schema-contract.md`。
- 测试：`crates/xref-server/tests/context_refs.rs` 4 项 HTTP fixture 用例覆盖
  混合 file/xref/refs 顺序/独立错误/单路由逐字段对拍、跨 origin 与 limit
  clamp、密集未定向 refs 行预算 partial 原样保留、多个 refs items 触发共享
  8 MiB work 预算与 2 MiB output 预算（typed `batch_limit_exceeded` 与
  skipped），以及首屏字段/未知 `cursor`/`offset` 400 与旧 top-level 字段兼容。
  复现：`cargo test -p xref-server --test context_refs -- --nocapture`。
- `crates/xref-server/tests/context_refs_exact_path.rs` **8 passed**（#150 + #267 新增显式 cursor 续页/绑定/错误/预算用例）：
  HTTP fixture 对默认/显式/未知/空/l1 origin、L1 fallback、空格/`+`/`%`/CJK、
  NFC/NFD 分目录及翻转反例、前缀/大小写/符号隔离逐项与同 pin 单 GET 精确
  oracle 字段对拍；205 refs limit=200 两页 + limit=1000 末页 + 空命中 +
  v2 cursor 绑定与 v1/v2 双向隔离；真实 partial 行证据与 page budget 延迟
  完整行的 `terminal`/`complete`/`evidence_*` 区分；null/非字符串/空/非法/
  control/>4096 字节/4096 接受、limit 0/1001 不 clamp、exact 模式 limit 负数/
  超 `usize`/浮点/字符串/bool/数组/对象/null 均 item-local typed 400 且前后
  合法 sibling 保留（旧无 exact_path 的 `limit=-1`/非整数/溢出仍请求级 400，
  null 旧语义保持）、offset 冲突、不存在 symbol 的 item-local typed 错误及前后
  sibling 保留，旧 offset/cursor/错误类型/缺字段仍请求级 400、错 pin 批级 409、
  16 items/256 KiB 上限不变；
  缺失默认/显式 origin posting 表时 item-local typed 409
  `refs_exact_path_unavailable` 且 sibling/旧 refs 正常、只读验证无隐式重建；
  混合合法/错误/共享 8 MiB work 与 2 MiB output 预算边界结算且成功项不丢、
  旧 refs item 无 exact_path 时响应/limit clamp/v1 cursor 逐字段不变。
  复现：`cargo test -p xref-server --test context_refs_exact_path -- --nocapture`。
- `crates/xref-cli/tests/context_refs_exact_path_serve.rs` **1 passed（真实
  TCP）**（#150）：真实 Git A/B + 两 origin SCIP + 真实 `xref serve` 两代
  服务：mixed context 与同 pin 直接 HTTP 逐字段对拍、literal 空格/`+`/`%`/
  CJK、NFC/NFD 分目录正例与翻转/大小写/前缀/前导空格反例、default/ctx-a/
  ctx-b/L1 fallback、205 两页/末页/空、真实 partial 证据、v2/v1 cursor 跨
  path/origin/symbol/mode/pin 负控、错 pin 批级 409、null/非字符串/空/非法/
  control/>4096/4096、limit 0/1001、exact 模式 limit -1（明确 message）/
  超 usize/字符串/null item-local typed 400 与前后合法文件 item 保留（旧
  refs 无 exact_path 的 limit=-1 仍请求级 400 无 items）、offset 冲突 item
  隔离与 sibling 保留、旧 schema 请求级 400、真实 8 MiB shared work 预算
  mixed batch（此前与
  中间错误后的合法项不丢）、真实旧格式缺 origin posting 表 typed item 409
  且 sibling/旧 refs 正常、只读验证无隐式重建。
  复现：`cargo test -p xref-cli --test context_refs_exact_path_serve -- --nocapture`。
- `tools/test_api_v1_schema.py` 补充真实 HTTP context exact_path item 正/负控
  与旧格式 `refs_exact_path_unavailable` item error 对
  `docs/api/schemas/context-item-error.schema.json` Draft202012 校验。
- #267 显式 exact_path refs cursor 回归：`crates/xref-server/tests/context_refs_exact_path.rs`
  新增 230 行 fixture 三页（80+90+60）两次 keyset continuation、limit change
  37→200、cursor replay、literal CJK/space/+ /% path、null/非字符串/空白/
  padded/非法/超长/v1/跨 path-origin-symbol/跨 snapshot/offset/legacy 正负控、
  错误 sibling 隔离与 CURRENT/SQLite/源码不变；既有 work/output 预算测试追加
  cursor 页批次证明 work/output 预算不被绕过；`lib.rs` 单测证明 expired
  deadline 下 cursor item 保持 skipped/0 source read；CLI 真实 Git A/B + 两
  origin SCIP/TCP 用例追加 context 60+75+70 三页逐字段 GET v2 对拍、205 行
  实际 SQLite `ref_occurrence_keys` + `git show HEAD:src/many.c` raw blob
  byte/UTF-16 oracle、literal path continuation、origin 游标绑定、16-item
  cursor 错误矩阵、跨 A/B cursor、真实 8 MiB source work 与 2 MiB output
  cursor 批次、只读验证；retained context 测试追加 cursor/default 字节级
  parity 与 expired deadline；`tools/test_api_v1_schema.py` 更新 request
  schema legal/负控与 OpenAPI 断言并新增 `RefsDataContractHttpSchemaTest`
  真实 TCP 多页/edge index 186+19 partial 页预算/partial occurrence/no-hit/
  错 path-origin-symbol-v1-跨代/oversize/legacy/immutability 用例。
  复现：`cargo test -p xref-server --test context_refs_exact_path -- --nocapture`、
  `cargo test -p xref-server --test retained_http_context_batch -- --nocapture`、
  `cargo test -p xref-cli --test context_refs_exact_path_serve -- --nocapture`、
  `XREF_BIN=$PWD/target/release/xref python3 tools/test_api_v1_schema.py -v`。
- 复现：`cargo test -p xref-server --test context_refs_exact_path -- --nocapture`、
  `cargo test -p xref-cli --test context_refs_exact_path_serve -- --nocapture`、
  `XREF_BIN=$PWD/target/release/xref python3 tools/test_api_v1_schema.py -v`。
- #270 `symbol_location` item 测试：共享 helper 从 #105 `v1_symbols_location_in`
  提取（GET 契约逐字段不变）；`crates/xref-server/tests/context_symbol_location.rs`
  真实 TCP/Git A/B/SCIP/加载 SQLite 固定快照与 raw `git show <commit>:<path>`
  raw SQLite 独立 oracle：同 bare ID 跨 A/B 位置不同、同名异身份、CRLF+é
  与 non-BMP emoji 原始 byte 列非 UTF-16、SCIP external 的 200
  `no_readable_location` 无 `location`、未知 id 404 item-local、0/负数/
  `i64::MIN` item-local `bad_request`、4096 行成功最后一有效 declaration/
  4097 行 item-local `symbol_location_limit_exceeded`（GET 仍 500 同 code）、
  mixed batch sibling 隔离/真实 `response_bytes`/partition/重复确定性/
  `symbol_location_items_ok`/按实际 line-index 扫描的 `file_bytes_read`、结构请求 400（缺/非整数/
  浮点/指数/bool/null/数组/越界 i64/额外 snapshot/root/path/origin/offset/
  cursor/field，无 items）、错 pin 409 优先、大 identity 元数据 2 MiB 输出
  预算 typed `response_bytes` 无 data/后续 skipped、dirty/untracked 隔离、
  capabilities 无新字段、CURRENT/索引/工作树只读不变。新增真实 Git/TCP 大文件
  测试（~1,048,620 B，10 个重复 symbol_location items）：7 个各计一次真实扫描
  共 7,340,340 B 后第 8 个在读取前被 `request_work_bytes` 拒绝，后续 skipped；
  同批 search sibling 先用 2×file bytes 后仅 5 个 symbol_location 成功，第 6 个
  预读拒绝；file sibling 先用 1×file bytes 后 6 个成功、第 7 个预读拒绝；unknown/
  0/负数 early reject 批次 `file_bytes_read=0`。相邻真实 TCP 对照测试
  `context_symbol_location_invalid_candidates_charge_actual_scan_before_no_readable`：
  保留合法 byte range 但 line cache +100 的候选真实扫描文件后返回 200
  `no_readable_location` 且无 `location`，`file_bytes_read=file_size`；同批无
  location rows 的 known symbol 同样成功 `no_readable_location` 但不再扫描/计费，
  批次总计仍为 1×file_size。`lib.rs` 单测
  `context_symbol_location_deadline_and_real_scan_budget_charge` 证明 expired
  deadline 零查询/零 source bytes、预算已满的 located 查询读取前拒绝、正常查询
  精确计费实际文件字节并与 GET parity、0/负/未知错误不耗 source bytes；
  `symbol_location.rs` 单测证明 `SearchReadBudget` before 拒绝不扫描、after 拒绝
  保留真实扫描计费、同 item line-index cache 只计一次、候选间 deadline 检查、
  unknown/cheap reject 零调用；retained context 测试追加与默认 router 字节级
  parity、direct GET parity、两次 located 精确计费 2×source bytes、expired
  deadline 零 source bytes；`tools/test_api_v1_schema.py` 更新 request/response/
  item-error schema legal/负控、work checker、semantic checker 与 OpenAPI
  断言，真实 TCP 用例核对两次 located item 的 `file_bytes_read` 为 2×文件大小。
  复现：
  `cargo test --locked -p xref-server --test context_symbol_location -- --nocapture`、
  `cargo test --locked -p xref-server --lib context_symbol_location_deadline -- --nocapture`、
  `cargo test --locked -p xref-index --lib symbol_location_budget_admission -- --nocapture`、
  `cargo test --locked -p xref-server --test retained_http_context_batch retained_http_context_symbol_location -- --nocapture`、
  `XREF_BIN=$PWD/target/release/xref python3 tools/test_api_v1_schema.py ContextBatchContractTest -v`。
- #311 search 显式 mount 测试：`crates/xref-server/tests/search_mount_selector.rs`
  新增 `context_search_explicit_mount_real_git_ab_oracle_errors_and_retained_parity`
  （真实 Git/.repo A/B 多 mount/父子嵌套/近邻/同 project/Unicode/空格/`+`/`%`/
  dirty live，raw `git show` blob/UTF-16 oracle、global top-K 被别的 mount
  占满 scoped K 正确、#309 direct GET `scope_evidence=1` data 逐字段对拍、
  空命中/regex/full-scan/partial/next_offset、混合 scoped/unscoped batch、
  item-local 404/409/400 保留 sibling、subset 未选中 404、unsupported 409、
  legacy 409、默认与 retained fixed context router 响应字节一致）；
  `crates/xref-server/tests/context_search.rs` 新增
  `context_search_explicit_mount_request_errors_plain_catalog_and_item_local_isolation`
  与 `context_search_exact_8mib_boundary_zero_source_sibling_scope_errors_and_skipped_tail`
  （真实 2×2 MiB source：scan+render 独立按 blob 长度核算恰好 8 MiB，精确边界
  上 scope 400/409 零读取、零-source relationships sibling 成功、下一正读取
  typed `batch_limit_exceeded` 无 data、尾项 skipped、真实 `response_bytes`）；
  `crates/xref-server/src/lib.rs` 单测
  `context_search_explicit_mount_parse_and_plain_catalog_error_priority` 覆盖
  omitted-only 解析、结构 400、实际 item 错误顺序与旧 8 字段兼容；
  `tools/test_api_v1_schema.py` 更新 request/response/item-error schema 语义与
  `ContextBatchContractTest`，并在 `SearchMountHttpSchemaTest` 新增
  `test_context_search_scoped_real_tcp_parity_errors_budget_and_schema` 真实
  TCP 对拍/oracle/错误/混合 batch schema 验证。
- #263/#311 search item 测试：`crates/xref-server/tests/context_search.rs` **6 passed**（原 4 项 + #311 新增 2 项）
  （mixed file/xref/refs/relationships/search 与 GET 首屏逐字段对拍、重复/空/
  无命中/Unicode CRLF UTF-16 与 byte ranges、默认 100/显式 200/limit 0/201
  严格 item-local 与 unknown 字段/缺失或错型 q/负/浮点 limit 请求级 400、
  错 pin 批级 409、filter 查询；单 search item 精确计费 6×600 KiB = 候选
  扫描 3 文件 + coordinate render 再读 3 文件；16 search items 共享 8 MiB
  在 13×600 KiB 处停于下一候选读取**之前**（used=7,987,200，剩余小于下一
  文件长度），第 3 项 typed `batch_limit_exceeded` 无 data、后续 skipped；
  16 个 200-hit 大 snippet search items 命中共享 2 MiB 输出预算 typed
  `response_bytes` 无 data/后续 skipped）；`crates/xref-server/src/lib.rs`
  单测 `context_search_deadline_and_work_admission_fail_before_any_read` 证明
  expired batch deadline 不读任何源码、work 已满在首个候选读取前拒绝且
  strict limit 错误不读源码；`crates/xref-index/src/search.rs` 单测
  `search_read_budget_checks_before_blocks_and_charges_actual_bytes_deterministically`
  用独立计数 hook 证明 before 准入拒绝时第 3 个候选完全未读（仅 2 次 9 字节
  after 计费）、after 拒绝仍计入已发生的真实读取且后续无调用、成功 hook 结果
  与普通 search 完全一致；`crates/xref-server/tests/retained_http_context_batch.rs`
  `retained_http_context_search_item_parity_errors_work_and_expired_deadline`
  覆盖 retained router search 与同 pin 直接 GET/default router 对拍及注入
  expired deadline 的 0 读取 typed partial；`crates/xref-cli/tests/context_search_serve.rs`
  **2 passed（真实 Git/TCP）**：真实 Git A/B + dirty/untracked 工作树 + 真实
  `xref serve` 混合 16-item 五 kind 逐字段对拍（含 repeated search、205 行
  default 100/limit 200/limit 1 partial、Unicode CRLF `中x😀 needle` 与
  真实 `git show HEAD:u.txt` blob 独立计算 byte/UTF-16 坐标、emoji、空/无命中、
  limit 0/201 与未知字段/负/浮点 limit/缺失 q 边界、错误 sibling、错 pin 409、
  旧 GET limit 0/999 clamp 与空 q top-level 400 不变、capabilities 不变），
  以及真实 Git 三文件 600 KiB 预算精确计费/重复请求确定性/GET 独立性、长路径
  2 MiB 输出预算；`tools/test_api_v1_schema.py` 更新 request/response schema
  legal/mutation 正负控、OpenAPI `#263`/search 声明检查，并新增真实 TCP
  search parity/strict/unknown 边界与 4.3 MB 文件 render 再读前拒绝的精确
  计费用例（`ContextBatchHttpSchemaTest`）。复现：
  `cargo test -p xref-index --lib search_read_budget_checks`、
  `cargo test -p xref-server --test context_search -- --nocapture`、
  `cargo test -p xref-server --test retained_http_context_batch retained_http_context_search -- --nocapture`、
  `cargo test -p xref-cli --test context_search_serve -- --nocapture`、
  `XREF_BIN=$PWD/target/release/xref python3 tools/test_api_v1_schema.py ContextBatchContractTest ContextBatchHttpSchemaTest -v`。
- #264 MCP `openxref_context` search item 薄适配测试：`crates/xref-cli/tests/mcp_stdio.rs`
  新增 3 项并更新既有 schema/本地边界断言（全套 22 passed）：真实 public Git A/B + dirty/untracked
  工作树 + 两 origin SCIP + 真实 `xref serve` TCP + 真实 `xref mcp` stdio，
  同一 pinned 16-item batch 混合全部五 kind（file/xref/refs/relationships/search）
  与直接 `POST /api/v1/context` 逐字段对拍，search data 与直接 #263
  `GET /api/v1/search?...&offset=0` 首屏及真实 `git show HEAD:u.txt` 原生 blob
  byte/UTF-16 独立 oracle 对拍（重复 search、default 100/limit 200/limit 1/
  next_offset、Unicode CRLF/emoji、无命中/dirty 隔离、空 q/limit 0/201
  item-local bad_request 保留 sibling、旧四 kind 回归、错 pin 409 及 pin 优先、
  GET limit 0/999 clamp 与空 q top-level 400 不变）；真实 Git 三文件 600 KiB
  8 MiB 共享 work 预算（单 search 6×600 KiB 计费、16 items 13×600 KiB 停止、
  第 3 项 typed batch_limit_exceeded 无 data/后续 skipped、search_items_ok=2、
  重复请求确定/无跨请求预算状态）与长路径 2 MiB 输出预算；Mock TCP
  request recorder 证明一 batch 恰一 `POST /api/v1/context`、无
  GET `/api/v1/search`/retry/自动 follow、原始 JSON UTF-8 `q`（空格/控制/
  Unicode）与 limit 原样发送、exact_path refs 与 search 同批仍单 POST、
  200 partial/deadline(`next_offset`/`batch_deadline_exceeded`) pass-through、
  错 pin 409 单 POST、超 256 KiB search q 本地 typed 413 零请求、20 项本地
  schema/extra/limit/pin 负控（`isError:true` 400 零请求）与 stdout pure
  protocol/stderr empty；schema 更新为五分支（`search` required `kind`+`q`，
  `q` string，`limit` integer 1..=200 default 100，无 item 级
  `snapshot_id`/`root`/`offset`/`cursor`），tools 计数保持 22；
  `crates/xref-cli/tests/refs_exact_path_serve.rs` 同步五分支 schema 断言；
  `tools/verify_mcp_sdk_interop.py` 官方固定 SDK 1.27.0 mixed context 新增
  search item 与同 pin direct GET 首屏对拍（8 items/7 successful/单 POST，
  无 hidden GET/自动续页）并更新 schema 断言；`tools/test_verify_mcp_sdk_interop.py`
  同步报告期望。复现：
  `cargo test --locked -p xref-cli --test mcp_stdio -- --nocapture`、
  `cargo test --locked -p xref-cli --test refs_exact_path_serve -- --nocapture`、
  `python tools/test_verify_mcp_sdk_interop.py -v`。
- #274 MCP `openxref_context` 第六分支 `symbol_location` 薄适配测试：
  `crates/xref-cli/tests/mcp_stdio.rs` 新增 mock TCP recorder 用例
  `mcp_stdio_context_symbol_location_mock_single_post_raw_signed_i64_and_local_zero_requests`：
  合法 signed i64 边界（0、负数、`i64::MIN`、`i64::MAX`、`>2^53`、
  unknown positive）与 search/exact_path cursor refs sibling 同批原值仅一次
  `POST /api/v1/context`，raw body 保留精确十进制 JSON integer（不字符串化/
  clamp/舍入），item-local bad_request/not_found、partial deadline、
  limits/response_bytes/structuredContent/backend raw 逐字段一致，重复调用
  确定且每调用一 POST；missing/non-integer/float/1.0/exponent/overflow/
  underflow/string/bool/null/array/object/wrong type/extra snapshot/root/path/
  origin/offset/cursor/extra field 与 mixed exact_path refs raw token + 畸形
  symbol_location 全部本地 typed 400 `bad_request` 零 backend 请求，wrong pin
  一次 POST typed 409 + re-pin hint，无 retry；schema 更新六分支并保留 22-tool
  discovery。`crates/xref-cli/tests/mcp_context_symbol_location_serve.rs`
  **3 passed（真实 Git/SCIP A/B + 真实 `xref serve`/`xref mcp` stdio + loopback
  recording proxy）**：A/B 同 bare ID 不同位置、同名异身份、CRLF+é 与 non-BMP
  emoji 原始 byte 行列非 UTF-16（raw `git show <commit>:<path>` blob oracle）、
  SCIP external 成功 `no_readable_location` 无 location、未知/<=0 item-local
  isolation、4096 行 succeeds/4097 行 item-local `symbol_location_limit_exceeded`
  （GET 仍 500 同 code）、mixed batch sibling/`response_bytes`/work/limits parity、
  wrong/padded raw pin 409 pin 优先且 raw pin 原值转发、本地 closed schema 负控
  零请求、mixed exact_path refs v2 cursor continuation + symbol_location sibling
  （含 raw cursor null item-local 保留 sibling）、large-response 2 MiB partial
  typed `response_bytes`，以及与同 pin direct POST/direct GET/raw blob 逐字段
  对拍；large file ~1 MiB 用例覆盖 10 repeats 计费 7×file bytes 后第 8 个预拒
  skip、search sibling 2× 后仅 5 个 symbol_location 成功、file sibling 1× 后
  6 个成功、unknown/<=0 early reject `file_bytes_read=0`；invalid candidate
  扫描后 `no_readable_location` 仍计 bytes 而删除 location rows 的 known
  identity 0 bytes；CURRENT/索引/工作树只读不变。`refs_exact_path_serve.rs`
  同步六分支 schema 断言；`tools/test_api_v1_schema.py` 同步 OpenAPI/description
  断言；官方 pinned MCP SDK 1.27.0 `tools/verify_mcp_sdk_interop.py` 扩展
  handshake/tools discovery/context schema/context symbol_location 正例
  （located/no_readable/<=0/unknown/4097 cap 与 direct GET/context parity）、
  本地结构 400 零请求、legal signed i64 原值转发与 repeated workflow，并同步
  `tools/test_verify_mcp_sdk_interop.py` 报告期望。复现：
  `cargo test --locked -p xref-cli --test mcp_stdio -- --nocapture`、
  `cargo test --locked -p xref-cli --test mcp_context_symbol_location_serve -- --nocapture`、
  `cargo test --locked -p xref-cli --test refs_exact_path_serve -- --nocapture`、
  `python tools/test_verify_mcp_sdk_interop.py -v`、
  `XREF_BIN=$PWD/target/release/xref python tools/verify_mcp_sdk_interop.py --binary $PWD/target/release/xref`。
- #304 `relationship_neighborhood` item 测试：`crates/xref-server/tests/relationship_neighborhood.rs`
  在既有 #293 真实临时 Git A/B + 两 origin SCIP/dirty worktree fixture 上追加
  `context_relationship_neighborhood_real_git_scip_parity_oracle_errors_work`
  与 `context_relationship_neighborhood_dense_large_fields_hit_batch_response_cap_with_zero_source_work`：
  真实 loopback HTTP `POST /api/v1/context` 混合 file/xref/refs/relationships/
  neighborhood 16-item batch 与同 pin 直接 GET 13 字段逐项对拍、#282 library
  与独立 raw SQLite/BFS oracle 对拍；incoming/outgoing、depth 1/2、A/B 两
  origin、diamond/cycle/self-loop/平行 raw edges、external handle、未知 origin
  root-only 完整成功、原始空白/Unicode origin 不 trim 回显、node/edge/byte
  K/K+1 partial 与 root projection K-1/K 相邻正负控、unknown root 404、i64<=0/
  空或 NUL origin/非法 direction/越界 options item-local 400、结构缺字段/错型/
  null options/float/指数/超 i64/额外 pin/root/cursor/graph 字段请求级 400 无
  items、错/padded/CURRENT pin 批级 409 优先、A/B 代隔离；文件/邻居错项不污染
  sibling、neighborhood-only `file_bytes_read=0` 与
  `relationship_neighborhood_items_ok` 计数；旧 format-22 缺 source/target
  origin index item-local 409 `relationship_origin_index_missing` 且 file
  sibling 成功；16 个高 output 大字段 items 实际触发 2 MiB 累计 response_bytes
  上限（此前合法 sibling 逐字段等于直接 GET、超预算项 typed
  `batch_limit_exceeded` 无 data、后续 skipped、`file_bytes_read=0`）；caps
  不新增字段。`crates/xref-server/src/lib.rs` 单测
  `context_relationship_neighborhood_deadline_options_and_zero_source_work`
  覆盖 expired deadline 零查询/零 source bytes、选项/语义坏值零 source bytes、
  unknown root 404 零 source bytes 与严格结构解析（null/负/浮点/字符串/超
  usize/未知字段请求级拒绝）。`tools/test_api_v1_schema.py` 更新 request/
  response schema legal/负控、work checker、shared
  `check_relationship_neighborhood_data_semantics` 与 OpenAPI 断言。
- #307 `symbol_details` HTTP context item 测试：`crates/xref-server/tests/symbol_details.rs`
  在既有真实临时 Git/SCIP A/B + dirty C fixture 上新增
  `symbol_details_context_batch_real_git_scip_shared_work_and_parity`、
  `symbol_details_context_batch_response_cap_typed_error_and_skipped` 与
  `symbol_details_context_large_item_cap_cannot_bypass_batch_8m_boundary`：
  真实 loopback HTTP 默认/explicit option context item 与同 pin 直接 GET
  `/api/v1/symbols/details` 24 字段逐字段对拍；同名异身份、`>2^53` 精确
  high ID（`9_007_199_254_740_995`）与相邻 unknown、external/no stored 零
  扫描、K/K+1 `location_limit`（5 成功/4 partial）、compact core output
  bytes K/K+1 与 metadata-too-small item-local 500 保留 sibling、<=0/business
  option 越界 item-local 400 保留 sibling、16-item 达标；invalid candidate
  真实 line-index 扫描后 `no_readable_location` 仍计实际字节；同 item 多
  location 复用一次扫描 vs 跨 item 重扫分别计费；item 内层
  `max_source_read_bytes=1` 成功 `source_read_budget` partial 不吞后续 sibling；
  混合 file/search/symbol_location/refs/relationships/relationship_neighborhood
  + symbol_details 批 `file_bytes_read` 等于各 item 独立 bytes 之和；结构
  缺失/null/字符串/bool/float/1.0/指数/超 i64/越界 usize/未知字段请求级 400
  无 items，错 pin 批级 409 无 item work；大文件（4 MiB）真实 8 MiB outer
  cap exact：file item 先读满 4 MiB 后，一个 64 MiB item cap 的
  symbol_details 成功再计 4 MiB 达到 8 MiB，后续同 item 在 admission 被
  typed `batch_limit_exceeded/request_work_bytes` 拒绝、无 data、后续
  skipped，独立 GET 与单独 64 MiB item 批次仍成功，证明大 item cap 不能
  绕过外层 batch cap。2 MiB 响应预算用例用 ~180KB signature 的 metadata-only
  symbol_details 16 连发触发共享 `response_bytes`：此前成功 item 逐字段等于
  直接 GET，首个超预算 item 为 typed `batch_limit_exceeded`（
  `limit.kind="response_bytes"`）无 data、后续 skipped，`response_bytes` 等于
  实际原始字节且 `<=2 MiB`，`file_bytes_read=0` 且 `symbol_details_items_ok`
  等于成功项数。`crates/xref-server/src/lib.rs` 单测
  `context_symbol_details_deadline_budget_scans_and_zero_source_paths` 覆盖
  expired deadline、同 item 多 location 一次扫描、跨 item 重扫、scanned
  invalid candidate 计费、no stored/unknown 0、<=0/业务 option/metadata
  错误、internal partial 0 扫描、64 MiB item cap 在 batch 仅剩 1 B 时预拒与
  严格结构解析边界。`tools/test_api_v1_schema.py` 更新 request/response/
  item-error schema legal/负控、kind/work checker、OpenAPI 断言并新增真实
  TCP `test_context_symbol_details_real_tcp_parity_shared_work_and_errors`；
  `tools/bench-agent-workflow-ab.py` 与
  `tools/verify_agent_workflow_ab_report.py` 同步 additive work 字段
  （兼容 pre-#304/#304/#307 三种闭集）与 `symbol_details` kind，测试见
  `tools/test_bench_agent_workflow_ab.py`。复现：
  `cargo test --locked -p xref-server --lib context_symbol_details -- --nocapture`、
  `cargo test --locked -p xref-server --test symbol_details -- --nocapture`、
  `cargo test --locked -p xref-server --test context_symbol_location -- --nocapture`、
  `XREF_BIN=$PWD/target/release/xref python3 tools/test_api_v1_schema.py ContextBatchContractTest ContextBatchHttpSchemaTest -v`、
  `python3 tools/test_bench_agent_workflow_ab.py -v`。
- `crates/xref-server/tests/context_relationships.rs` **3 passed**（#128）：真实
  两 origin SCIP + nullable `source_file` fixture，同一批 mixed file/xref/refs/
  relationships（16 items 上限内）逐项对拍直接路由 `data`，覆盖 incoming/
  outgoing、各 origin/无 origin、raw source/target、四 flags true/false、
  source_file null、稳定顺序、limit 默认/边界/truncated 与空结果、not_found/
  非法或空 direction/limit 0/101 item 错误隔离且后续合法 sibling 成功、请求级
  缺字段/未知字段 400、错 pin 批级 409 无回落、relationships-only
  `file_bytes_read=0`、`relationships_items_ok`/capabilities；旧 format-22 缺
  复合 origin 索引时 filtered item 为 typed `relationship_origin_index_missing`
  无空成功/无回落，同时无 origin 查询与 file sibling 正常；密集 105 边长字段
  结果 100/truncated 单跳上限保持，多 item 进入 2 MiB 累计响应预算时返回 typed
  `batch_limit_exceeded` 无越界 `data`、后续 items skipped。
- `crates/xref-cli/tests/context_relationships_serve.rs` **1 passed（真实 TCP）**：
  真实 Git A/B + 两 origin SCIP，两代真实 `xref serve` 同批 file/xref/refs/
  relationships 与同 pin 直接 HTTP 逐字段对拍；A 专属 symbol handle 在 B 代
  `not_found` 且 B sibling 正常；错 pin 批级 409 不回落；真实旧索引缺复合
  origin 索引 TCP item typed error 且 sibling 成功。
- 复现：`cargo test -p xref-server --test context_relationships -- --nocapture`、
  `cargo test -p xref-cli --test context_relationships_serve -- --nocapture`。
- 部署可达性：当前公开 Tomcat proxy 只放行 GET 与 `POST /api/v1/search`，对
  `POST /api/v1/context` 有意返回 `405`；context batch 仅限 loopback/受信任
  调用方（MCP stdio 等直接访问 `127.0.0.1` 后端）。公开暴露需单独设计 proxy
  侧 body 大小/超时上限并扩展 ProxySmoke，不在当前契约内。
- 口径提醒：`limit_status.used` 在 `response_bytes` 限额下是触发限额前已用的
  item 字节数，而顶层 `response_bytes` 始终是最终响应 JSON 的实际字节数；
  慢 body 读取超时当前映射为 `400 bad_request`（非 408），客户端不能仅凭
  status/code 区分 JSON 格式错误与读 body 超时，后续如需机器区分再新增 typed
  code。

## 7. `GET /api/v1/symbols`

请求：`name`（必填；**escaped SQLite literal LIKE `%name%`** 子串匹配，
`%`/`_`/反斜线按字面匹配；保留 SQLite LIKE 的 ASCII 大小写不敏感行为，不宣称
全 Unicode case fold；空字符串 `name=` 按既有行为合法并匹配全部 symbol）、
`role?`（只允许 `definition` / `declaration`，其他值 400）、`limit`（合法
非负整数，默认 50，服务端 clamp 到 `1..=500`）、`offset`（无状态，合法
`0..=10000`，超过 400 不静默 clamp）、`snapshot_id?`（出现时与已加载内存
snapshot 字节级精确相等，不 trim；空/空白包裹/未知 pin 均 409
`snapshot_mismatch`，pin 校验先于 origin/role/offset 等 query 校验）。

实际排序（`Store::search_symbols` SQL，**不是**旧 handler 注释的
`(name, id)` 简写）为：

```sql
ORDER BY (s.name = ?2) DESC, length(s.name), s.name, s.id
```

即精确同名优先，再按 `length(name)`、`name`、`symbol id` 升序。例：同时存在
`foo`/`afoo`/`zfoo`/`aafoo` 时，`name=foo&limit=2` 两页依次为
`[foo, afoo]`、`[zfoo, aafoo]`。普通未知 query 参数按全局约定忽略
（含 `future`、`path`、`root`、`commit`、预算/`deadline_ms`）；缺失/重复
known 参数、非法 numeric/role 等为 400。

`origin` 不是该 endpoint 的 filter：symbol 身份跨 origin 共享，显式传入
`origin`（**包括空值 `origin=`**）返回 `400 bad_request`，而不是静默忽略。

返回闭集：`snapshot_id`、`symbols[]`（`symbol_id`、`name`、`kind`、`path`、
`role`、`start_byte`、`end_byte` 0-based byte 与 `start_line`/
`start_character`/`end_line`/`end_character` 0-based UTF-16）、
`next_offset`、`complete`。`role=definition` 用于 Definition 搜索模式；
默认 Symbol 模式同时返回声明和定义的代表位置。每个 symbol 只返回一个代表
位置：不指定 role 时 definition 优先、再最小 location id；指定
definition/declaration 时只选该角色并沿用同一选择顺序。

分页严格无状态：`next_offset` 仅在 `has_more && returned > 0 &&
offset + returned <= 10000` 时输出数值；**`complete=false` 且
`next_offset=null` 在 offset 硬上限（10000）后仍有候选时是合法结果**，不能套用
`complete == (next_offset != null)` 的错误不变量；`complete=true` 时
`next_offset` 必为 `null`，非空数值 `next_offset` 时 `complete` 必为
`false` 且页面必须非空、`next_offset >= returned`（offset 非负）；空
`symbols:[]` 合法但此时必为 `complete=true, next_offset=null`，空页不可能
`complete=false` 或数值 `next_offset`。

代表位置不等于枚举该 identity 的所有 occurrence。多 origin/多定义位置必须通过
既有 `/api/v1/xref` 查看完整 targets，不能把这里的代表位置当成唯一已解析
目标。`symbol_id` 是 SQLite i64、仅在当前 snapshot/generation 内代表该
identity，**同一整数在不同 snapshot 不保证是同一 symbol**，不能跨 snapshot
当作相同身份。

**#202 契约 formalize**：OpenAPI 新增第 15 条既有路径 `GET /api/v1/symbols`
（`operationId=listSymbols`，GET-only 默认 HEAD fallback）与
`docs/api/schemas/symbols-response.schema.json`；独立 helper
`check_symbols_data_semantics` 校验闭集 shape、SQLite i64/u32 数值界限、
`symbol_id` 唯一、`next_offset/complete` 耦合与可证明范围，并在提供
request/独立 SQLite+Git oracle context 时校验 snapshot/role/顺序/身份/代表
位置/坐标；不把 loader 接受的合法字符串/ID 限制为 builder 输出。无生产查询、
路由、CLI/MCP/Web/部署或索引格式改动。

## 8. `GET /api/v1/files`

请求：`path`（必填；**escaped SQLite literal LIKE `%path%`** 子串匹配，
`%`/`_`/反斜线按字面匹配；保留 SQLite LIKE 的 ASCII 大小写不敏感行为，不宣称
全 Unicode case fold；空字符串 `path=` 按既有行为合法并匹配全部已索引文件）、
`limit`（合法非负整数，默认 100，服务端 clamp 到 `1..=500`；负数/非法/溢出
400）、`offset`（无状态，合法 `0..=10000`，超过 400 不静默 clamp）、
`snapshot_id?`（出现时与已加载内存 snapshot 字节级精确相等，不 trim；空/空白
包裹/未知 pin 均 409 `snapshot_mismatch`）。

Query 值按 URL form 解码（`+` 解码为空格，字面 `+` 需 `%2B`；空格可写 `+` 或
`%20`）；解码后 `%`/`_`/反斜线均按字面匹配。解码后 `path` 中嵌入 NUL
（`%00`）保持既有 SQLite LIKE 行为：服务端构造的 `%escaped%` pattern 在
SQLite LIKE 中于首个 NUL 终止，因此 `path=%00` 等价 pattern `%`（匹配全部
已索引文件），`alpha.txt%00suffix` 截断为 `%alpha.txt`（仅匹配以
`alpha.txt` 结尾的路径），`alpha%00suffix` 截断为 `%alpha`（仅匹配以
`alpha` 结尾的路径）；这是既有边缘行为记录，不在契约 formalize 中修改生产
query/route/SQL。普通未知 query 参数（含 `future`、
`origin`、`root`、`commit`、预算/`deadline_ms`）按既有行为忽略；缺失/重复
known 参数、非法 numeric 等提取期语法/类型错误为 400（在 handler pin 校验
之前）；可解析 query 的 offset 上限语义校验发生在 pin 校验之后，例如
`snapshot_id=wrong&offset=10001` 返回 409。

实际 SQL（`Store::search_files`）为：

```sql
SELECT path, lang, size, mtime FROM files
WHERE path LIKE ?1 ESCAPE '\'
ORDER BY path LIMIT ?2
```

即 escaped literal `%path%` 子串匹配，再按 SQLite 默认 **BINARY** collation
`ORDER BY path`（UTF-8 字节序；大小写不折叠、不做 Unicode normalization）。
同 basename 不同目录都会作为不同路径返回。

返回闭集：`snapshot_id`、`files[]`（`path`、`lang`、`size`、`mtime`）、
`next_offset`、`complete`。这些是索引捕获的 SQLite `files` 行元数据，不是
读取任意磁盘文件路径，也不是当前文件系统实时状态：

- `path`：索引中的 repo-relative 原样路径（`/` 分隔、保留原始大小写）。
  已加载索引中路径唯一：`files.path_key TEXT NOT NULL UNIQUE`，且
  `path_lookup_key(path)` 原样返回 `path`（恒等，不做 casefold/normalization），
  `insert_file` 以 `path_key` upsert；该唯一性来自 `path_key`/loader 证据，
  不是把 `path` 列误称为 DDL UNIQUE。
- `lang`：SQLite `files.lang TEXT NOT NULL` 的已存文本（Rust
  `FileSearchRow.lang: Option<String>` 只是 rusqlite 读取包装，NOT NULL 列在可
  加载索引中不会产生 SQL NULL）；不施加 builder-only 枚举限制（SQLite TEXT
  允许空/CR/LF），正常 loader 写入检测到的语言名。该表自引入即为
  `lang TEXT NOT NULL`、无迁移/ALTER 路径，loader 只加载 format 22；对真实
  loader 生成的 format 22 SQLite 副本执行 `UPDATE files SET lang=NULL` 被
  SQLite `NOT NULL constraint failed: files.lang` 拒绝（`FileMeta.lang` 亦为
  非可选 `String`，只有 `FileSearchRow.lang` 是读取包装）。
- `size`：索引捕获时的实际字节长度（`bytes.len()`，受 `max_file_size` 限制），
  不是当前 stat；SQLite `INTEGER NOT NULL` 直接按 i64 读取，DDL 无 CHECK，
  契约允许完整 SQLite i64 范围。
- `mtime`：索引捕获时文件 `metadata().modified()` 的 Unix **毫秒**
  （`duration_since(UNIX_EPOCH).as_millis() as i64`；获取失败或 epoch 前为 0），
  不是 Git commit time、不是秒、也不在查询时重新 stat；SQLite `INTEGER NOT NULL`
  按 i64 读取，DDL 无 CHECK，允许完整 SQLite i64 范围。

分页严格无状态（与 §7 同型）：`next_offset` 仅在 `has_more && returned > 0 &&
offset + returned <= 10000` 时输出数值；**`complete=false` 且
`next_offset=null` 在 offset 硬上限（10000）后仍有候选时合法**；`complete=true`
时 `next_offset` 必为 `null`；非空数值 `next_offset` 时 `complete` 必为
`false`、页面必须非空且 `next_offset >= returned`；空 `files:[]` 合法但此时必为
`complete=true, next_offset=null`，空页不可能 `complete=false` 或数值
`next_offset`。

GET 注册只有 `.get(v1_files)`，无显式 HEAD 405：axum 默认 GET fallback 处理
HEAD 并剥离 body（同状态/头，空 body）；其他 method 405。用于 File Path 搜索
模式。

**#205 契约 formalize**：OpenAPI 新增第 16 条既有路径 `GET /api/v1/files`
（`operationId=listFiles`，GET-only 默认 HEAD fallback）与
`docs/api/schemas/files-response.schema.json`；独立 helper
`check_files_data_semantics` 校验闭集 shape、SQLite i64 数值界限、lang 非 null
文本、path 页内唯一、`next_offset/complete` 耦合与可证明范围，并在提供
request/独立 SQLite+Git oracle context 时校验 snapshot/请求子串匹配/顺序/
路径/lang/size/mtime 行精确相等；不把 loader 接受的合法字符串/i64 限制为
builder 输出。无生产查询、路由、SQL、CLI/MCP/Web/部署或索引格式改动。

## 8.1 `GET /api/v1/files/prefix`（#60/#74/#219 raw-prefix keyset；#235 契约 formalize）

独立读路由（默认 serve 既有路径），不改变 `/api/v1/files` 子串/`offset`、
`/api/v1/files/basename`、`/api/v1/files/basename-prefix` 或 opt-in retained
#219 adapter；#235 仅 formalize docs/OpenAPI/error schema/Draft2020-12 success
schema/Python 独立语义校验与真实 Git/SQLite/TCP oracle，不改生产 Rust/默认
serve/retained/CLI/MCP/Web/索引格式/其它路由。**修正旧文历史不一致**：`prefix`
是必填 query 字段，缺失（不传）为 400 `bad_request`；只有显式 `prefix=` 空串
合法（按 #60 语义匹配全部非空路径并按完整路径升序续页）。

### 请求（实际 `V1FilesPrefix`/`ApiQuery`，非 strict whitelist）

- **参数**：`prefix`（`String` 必填）、`snapshot_id`/`limit`/`cursor`（可选）。
  未知扩展参数按既有 extractor 忽略（不能改变固定授权 root/记录 revision/
  快照选择）；重复的已知字段由 `serde_urlencoded` 报 typed 400
  `bad_request`（如 `prefix=a&prefix=b`、重复 `limit`/`cursor`/`snapshot_id`）。
  一次 form/percent 解码且不回写、不二次解码：raw `+` 解码为空格、字面 `+` 需
  `%2B`、字面 `%` 需 `%25`、`%252B` 解码为字面 `%2B`；malformed percent（如
  `%ZZ`）保持字面字节、不报错；无效 UTF-8 percent 字节（如 `%FF`）由真实
  extractor **lossy 替换为 U+FFFD**（非 400），均按实际 `serde`/form 行为记录
  与测试，不收紧 strictness。
- **`prefix` 匹配**：原始完整路径 UTF-8 字节 `starts_with(prefix)`，大小写敏感，
  最长 **4096 UTF-8 bytes**（不是 code points；ASCII 与多字节 4096-byte 前缀
  合法，如 1365 个 `中`+`a`，4097 bytes typed 400 `bad_request`）。不做 trim、
  大小写折叠、Unicode NFC/NFD 归一化、分隔符补齐、basename/目录段边界或
  glob/regex/wildcard 解释（`a` 也匹配 `ab`，`*`/`?`/`_`/`%`/`+`/空格/中文/emoji
  都是字面字节；不同目录同名文件是不同完整路径）；前缀本身允许空串、NUL/控制
  字符/斜杠/反斜杠（不套用 basename/path validator，以实际 library 为准）。
- **`snapshot_id`**：可选；缺失（`None`）选择当前已加载快照，不等于读取
  CURRENT 或隐式换代。任何提供的 raw 值（含空串、纯空白、前后空白/padded、
  LF/CR）按字节原样比较、不 trim；不等于实际加载快照即 409
  `snapshot_mismatch`（空串也是 409 而非 400），无 CURRENT/其他代/工作树
  fallback。loaded generation id 合法包含 LF/CR/空白时 once-encoded 可原样匹配。
- **`limit`**：可选，默认 20，effective 数值 1..=100，不 clamp。解析完全复用
  `serde_urlencoded` 的 `Option<usize>`：ASCII decimal，允许可选前导 `+`
  （URL `%2B`）与前导零（含任意多前导零）；空串、空白、`-`/`-0`、小数、科学
  计数、非数字、溢出 `usize`、重复字段在 extraction 为 typed 400
  `bad_request`；解析成功但 0 或 >100 在 handler 为 typed 400 `bad_request`。
  响应**不回显 `limit`**，也没有 `total`/`offset`。
- **校验顺序/优先级**：extractor 一次解码先于 handler（缺 `prefix` 即 400，即使
  同时带错误 `snapshot_id`；重复/非法数字等 extractor 错误也先于 pin）；handler
  内依次为 `check_snapshot`（请求 pin 409）、`prefix` 字节长度（400）、`limit`
  范围（400）、cursor hex/JSON/内部一致性解码（400 `invalid_cursor` /
  `unsupported_cursor_version`）、cursor snapshot 绑定（409 `snapshot_mismatch`）、
  cursor prefix 绑定（409 `cursor_prefix_mismatch`）、只读查询。

### 成功 200 闭集 7 字段（`files-prefix-response.schema.json`）

顶层严格恰为 `snapshot_id`、`prefix`、`files`、`next_cursor`、`truncated`、
`complete`、`work`；没有 `limit` echo、`total`、`offset`、`file_id` 或其它
work/诊断字段。每项 `files` 严格恰为 `path`、`lang`、`size`、`mtime`：

- `snapshot_id`：实际加载的固定代 id，非空 loader safe generation component
  （镜像 `segments::is_safe_component`：非空、非 `.`/`..`、不含 `/` `\` `:` NUL；
  合法 LF/CR/空白允许且不 trim）；helper 另拒绝 Rust String/SQLite 不可表示的
  孤立 surrogate（JSON Schema 无法表达，helper-only）。
- `prefix`：一次解码后的原始 query 前缀逐字 echo（可为空/含控制/NUL/反斜杠/
  斜杠等；UTF-8 bytes ≤4096；schema `maxLength` 只是 code-point 上界）。
- `files`：按完整存储路径 UTF-8 字节非递减排序（等于按路径字节序；同路径按
  未暴露的内部 file id 升序）。`path` 为 SQLite `files.path TEXT NOT NULL`
  逐字原始路径（非空——`PathDirectoryIndex` 排除空 path 行；无额外长度/控制/
  CR/LF/NUL 限制），其完整路径字节必须 `starts_with(prefix)`；`lang` 为
  SQLite `files.lang TEXT NOT NULL` 不透明字符串（允许空/控制/CR/LF/NUL；null
  不可加载）；`size` 为 `PathPrefixEntry.size` u64，来自 `Store::all_files`
  读取 SQLite `size` i64 后 `as u64`（全 u64 域 `0..=2^64-1`，负 SQLite i64
  会 wrap 到高 u64 域；正常 builder 捕获真实字节数且受 `max_file_size` 限）；
  `mtime` 为捕获的 SQLite `files.mtime` 有符号 i64 全域（索引期 Unix
  milliseconds，不是 Git commit 时间也不是当前磁盘 stat）。
- **正常 Git 与可加载合成 metadata 的差异**：正常 Git/builder 路径唯一（builder
  写 `path_key=path` 且 `files.path_key`/`doc_id` 唯一），真实 Git fixture 排序
  严格递增无重复；但 SQLite `files.path` 本身无 UNIQUE 约束，`Store::all_files`
  不去重，手工注入/重建的可加载合成 metadata 可含重复 `path`（`path_key` 不同）
  与相同四字段 JSON 行，也可含控制/通配符/反斜杠/冒号等 Windows 文件系统不便
  创建的合法 TEXT 行（同 projection 的四字段 JSON 投影可完全相同）。因此 schema/helper **不得添加** `uniqueItems` 或严格升序
  规则，只要求非递减（允许相等重复，按 id 排序）；空 `path` 行被
  `PathDirectoryIndex` 排除，即使 `prefix=` 也不返回。
- **分页/truncated/complete**：`len(files)<=effective limit`；`truncated` 由单次
  K+1 lookahead 决定（`true` 当且仅当还有第 limit+1 个匹配行）：`truncated=true`
  必 `len(files)==limit` 且非空；`len(files)<limit` 必 `truncated=false`；恰好
  `len==limit` 可为 `truncated=false`（精确尾页无 K+1）或 `true`（真有 K+1）；
  `complete == !truncated`；`next_cursor` 非 null 当且仅当 `truncated=true`，
  尾页/空结果必 null。
- **`next_cursor`/游标 v1**：服务器输出为 **小写**偶数长度十六进制，编码 compact
  JSON（serde struct 字段顺序）closed 四字段 `v=1,snapshot_id,prefix,last_path`；
  响应 pin/prefix 与 `last_path` 必须绑定 echo，`truncated=true` 时
  `last_path = files[-1].path`（非空且 `starts_with(prefix)`）。请求 cursor 解析
  接受小写或大写 ASCII hex，raw 非空、偶数长度且 **≤32768 encoded 字符/字节
  （32 KiB cap；因只接受 ASCII hex，字符数=字节数）**，decoded JSON ≤16384
  bytes；`serde_json` closed struct `deny_unknown_fields`：接受空白/重排键/
  Unicode 转义等非 canonical JSON 且不回写；未知/缺失/重复字段、JSON 语法错误、
  非对象、类型错误为 400 `invalid_cursor`；`v` 为 u32 整数且不等于 1（如 0/2）
  为 400 `unsupported_cursor_version`，`v` 负数/超 u32/字符串/浮点等为 400
  `invalid_cursor`；`cursor.snapshot_id` 空、`cursor.last_path` 空、
  `cursor.prefix` UTF-8 bytes >4096 或 `!last_path.starts_with(prefix)` 为 400
  `invalid_cursor`。之后：cursor `snapshot_id` != 加载快照（如新代服务器+旧代
  游标、空白 wrapped snapshot）为 409 `snapshot_mismatch`；同 pin 下 cursor
  `prefix` != 请求解码 `prefix` 为 409 `cursor_prefix_mismatch`。
- **stateless seek**：续页是无状态 `upper_bound(after=last_path)` 的严格 `>`
  keyset seek，不验证 `last_path` 是否存在或上一页真实性/鉴权；不存在的合法
  anchor 仍按锚点 seek；`last_path == prefix` 也合法；不创建 session、无隐式
  CURRENT 换代或重排。**既有生产行为报告（均不修复，问题分开）**：
  (a) 在手工注入的可加载合成重复 `path` metadata 上，若页边界把一个重复 path 的
  多行拆开，续页 `after=last_path` 会跳过与 `last_path` 相同的剩余行（同页
  `limit` 足够大时可同时返回多行相同 path）；正常唯一 Git/builder 路径不会触发此
  skip。这是合成 metadata 专属界限，与 (b) 分开。
  (b) **真实 Git/正常 builder 的 cursor 转义放大与不可回放（既有生产缺陷）**：
  `encode_file_prefix_cursor` 无输出长度检查；serde JSON 把合法路径中的 C0 控制
  字节转义成 6 bytes（如 U+0001 占 6 个 JSON 字节），加上 prefix/last_path 重复
  与 hex 再 ×2，即使真实 Git/正常 builder（无 SQLite 注入、`files.path_key=path`）
  在 POSIX 合法文件系统上也可触发：例如 7 层每段 232-byte 目录 + `a.c`/`b.c`
  （path 1634 bytes、含 1610 个 U+0001、prefix 1631 bytes）的真实固定代 TCP
  `prefix` limit=1 HTTP 200/truncated=true 会发出 canonical v1 **>32 KiB**
  `next_cursor`（如 38866 字符）；原样带该 cursor 请求下一页因 decoder 32 KiB
  cap 返回 400 `invalid_cursor`（"cursor is empty, too long, or not hex-encoded"）。
  手工注入 >16 KiB `last_path` 的合成 truncated 页也会触发同类 >32 KiB 输出。
  因此**不能把发出大 cursor 的成功页误称可回放**，输出 schema 无 `maxLength`/
  helper 校验输出结构绑定也**不会修复**该生产缺陷。本票只 formalize/如实记录并
  加 POSIX-only 真实 Git/正常 builder regression（Windows NTFS 拒绝控制字节路径
  文件名，明确 skip；Linux CI 执行）；生产修复须独立切片：保留有限资源 cap/旧合法
  v1 读取兼容，考虑紧凑有界版本化 cursor，若极端不能表示要 fail-closed typed
  error，不发无法续页的成功 cursor；正常 Git 分页应能完整续页。

### `work` 闭集 6 字段

`algorithm` 恒为 `"sorted_path_prefix_binary_search"`；`binary_search_probes`
是排序非空路径列表上 lower_bound/upper_bound 二分的精确路径比较次数（依赖实际
路径总数与探测轨迹，**不是跨版本固定数**；列表为空时为 0，非空时 >0）；
`sequential_paths_checked` 是二分后顺序访问的候选路径数（含非匹配边界 break 或
单次 K+1 lookahead）：loadable 快照满足 `entries_returned <= sequential <=
entries_returned+1`、`<= limit+1`、`truncated=true => sequential == limit+1`、
空页为 0 或 1、正 sequential 必正 probes；`paths_accessed ==
binary_search_probes + sequential_paths_checked`；`entries_returned ==
len(files)`；`metadata_rows_read` 恒为 0（不读 SQL 元数据行）。另有两条本地可证
特例（#235 P2 窄修，不改生产）：(1) `prefix==""` 且 `complete=true` 时，因每个
非空 `path_order` 条目都匹配空前缀且完整页只可能走到数组尾停止（不存在 nonmatching
boundary break 或 missing-id skip——`path_order` 由 immutable `files` map 的键
建立，HTTP 查询使用同一 map），必有 `sequential_paths_checked == len(files)`；
(2) 若请求上下文明确为 cursor 缺省（无 cursor 参数，`requested_cursor=None`）且
`prefix==""` complete，还必有 `binary_search_probes == len(files).bit_length()`；
该 probes 等式**不适用于续页或未知 cursor 上下文**（续页 probes 依赖 anchor）。
普通非空 prefix 完整页仍允许 `sequential == len(files)+1`（如 `prefix=a` 返回
a.c 后检查 b.c 非匹配停止），空 prefix limit=1 truncated 页保留 lookahead
`seq==limit+1==2`。schema 编码闭集/静态界/`complete=!truncated`/`truncated<->非
null cursor`/空 files 耦合与 hex 形状；helper 编码动态工作等式/字节长度/输出
cursor 绑定、上述两条本地特例及可选请求上下文。

### 类型化错误、HEAD 与旧路由回归

- 400 错误码闭集：`bad_request`（缺/超长 prefix、非法/重复/越界 limit、
  extractor 失败）、`invalid_cursor`、`unsupported_cursor_version`；
  409 错误码闭集：`snapshot_mismatch`、`cursor_prefix_mismatch`；均
  `retryable=false` 闭集 error envelope。通用 worker/storage 失败为 sanitized
  500 `internal`（不伪造不可复现 500）；admission 503 `busy` 使用标准
  `retryable=true` + `Retry-After: 1`。`docs/api/schemas/error.schema.json`
  既有闭集补齐上述既有生产 cursor 错误码（仅 docs/schema formalize，不改生产）。
- **HEAD** 保持既有 axum GET fallback：同 status、`Content-Type`、
  `Content-Length`，空 body，真实执行 handler/extraction（非 405、非零查询）；
  200/400/409 错误 HEAD 同样保持相同状态/头和空 body。POST/PUT/DELETE/PATCH/
  OPTIONS 为 405；未知子路径 404。不改变 capabilities
  （`endpoints` 含 `/api/v1/files/prefix`、`features.file_path_prefix_cursor=true`）
  与 legacy `/api/v1/files` 子串/`/api/v1/files/basename` 行为/形状。
- **OpenAPI/schema/helper**：`docs/api/openapi-v1.yaml` 新增既有路径 GET 条目的
  operationId `getFilesPrefix`、参数（`prefix` 必填 `maxLength:4096`；可选
  `snapshot_id`/`limit` 1..=100 default20/`cursor`）、typed 400（enum 三码）与
  409（enum 两码）以及 500/503 响应；`docs/api/schemas/files-prefix-response.schema.json`
  为 Draft 2020-12 闭集 success schema（顶层/row/work closed、`files.maxItems=100`
  无 `uniqueItems`、`path.minLength=1`、`size` u64/`mtime` i64 全域、`next_cursor`
  lowercase even hex（`minLength=2`，无输出 `maxLength`——32 KiB cap 是请求解析上限）、
  `work.algorithm`/`metadata_rows_read=0` const、
  `allOf` 耦合）；`tools/test_api_v1_schema.py` 的
  `check_files_prefix_data_semantics` 做本地可证形状/UTF-8/安全 pin/prefix 字节
  界/非递减路径/输出 cursor canonical 解码绑定/limit-truncated-complete/work
  等式（含 empty prefix complete `sequential==len(files)` 与 cursor 显式缺省时
  `probes==len(files).bit_length()` 特例）/可选请求 echo 与 raw SQLite row
  oracle 对照。本地 helper 不宣称证明 SQLite row 来源、真实 Git blob/捕获
  size/mtime、K+1 真值、非特例精确 probes/sequential 或隐藏 id 顺序；这些由
  独立 oracle context 验证，明确区分真实 Git fixture 与合成 metadata。
- **测试**：新增 `FilesPrefixContractHttpSchemaTest`（7 项，Python；其中 6 项跨
  平台 Windows 本地实跑通过，1 项 POSIX-only 真实 Git 控制字节 cursor 放大
  regression 在 Windows 明确 skip、由 Linux CI/独立验收执行）：
  1. `test_openapi_schema_info_static_contract_and_semantic_mutations`：
     OpenAPI 29 路径/参数/错误码/描述/Schema 结构与静态 mutation 负控、
     helper 合法正控（空 prefix、NUL/控制/通配符、重复 path 允许、u64/i64 极值、
     4096-byte 多字节边界、schema maxLength code-point 与 helper bytes 分工、
     输出 cursor/工作等式/complete-truncated 耦合、oracle-only replacement、
     LF generation、P2-1 empty prefix complete `seq==len(files)` 的本地无 oracle
     拒绝/正控、cursor 显式缺省 probes=`bit_length` 与续页/未知上下文不误用、
     非空 prefix 正控等）。
  2. `test_real_git_abc_raw_ls_tree_sqlite_oracle_pins_encoded_queries_and_pagination`：
     真实 clean Git A/B/C（含 rename/delete/recreate/修改大小与捕获 mtime、
     dirty 工作树与 untracked、CURRENT 不变、只读指纹）raw `ls-tree -r -z`/blob
     与 SQLite rows 独立 oracle；nested/同名/`a` vs `ab`/Unicode NFC vs NFD/
     case/space/+/%2B/字面 `_[]` 路径；4096/4097 字节边界；1/20/100 分页、
     精确 K、K+1、尾页与 `prefix=` 全量；显式/隐式 pin（pinned server 隐式只
     返回其加载代，不回 CURRENT）、空/空白/wrapped 错 pin、unknown
     root/repo/commit 忽略；原 Old pin/游标；不修改 repo/index/CURRENT。
  3. `test_query_extraction_errors_head_cursor_cap_and_legacy_regression`：
     extractor 非 strict/重复/非法 limit（含实际 `+1`/leading zeros 接受）、
     raw once-decode（`+`/`%2B`/`%25`/`%252B`/`%ZZ`/`%FF` lossy/NUL/控制）、
     校验优先级、cursor 大小写 hex/空白/重排/Unicode 转义接受、不存在锚点/
     `last_path==prefix`/尾锚点/NUL 锚点 stateless seek、全部 cursor 400/409
     错误（hex/JSON/closed 字段/v/空/超界/绑定/32 KiB 编码与 16 KiB 解码精确
     边界）、HEAD GET-fallback 同 status/Content-Type/Length 空 body、405/404、
     capabilities 与 legacy `/api/v1/files`、`/api/v1/files/basename` 回归。
  4. `test_synthetic_metadata_duplicates_controls_extremes_and_duplicate_keyset_skip`：
     明确标注可加载合成 SQLite metadata（复制 index 注入）：重复 path 同页返回
     与页边界 keyset skip（既有生产行为报告）、重复空文件 path 不同 lang/
     i64-max mtime、控制/换行/tab/通配符/反斜杠/冒号/空 path 排除、u64-max size
     与 i64-min/max mtime、4096-byte 合成 path 精确匹配、控制字符 cursor JSON
     canonical 转义与续页。
  5. `test_bounded_seek_10k_and_100k_synthetic_metadata_work_counts`：
     可重现 10k/100k 合成 metadata 规模（150 真实行+噪声+200 hit，明确合成
     非真实 Git 文件）真实 TCP 早/深/尾/精确尾/空 no-hit/cursor 续页独立
     Python oracle 对拍，sequential<=8、entries/metadata/paths_accessed 等式、
     probes 依赖实际规模仅对数增长（10k/100k 同页访问量差 <=4）、深/尾页不随
     页序增长。
  6. `test_empty_prefix_complete_work_and_cursor_omitted_context_real_http`：
     小型真实 Git（仅 a.c/b.c）真实 TCP：`prefix=&limit=2` complete 页
     probes=2/seq=2/accessed=4，仅协调改 seq→3/accessed→5 的 schema-valid
     payload 无 oracle 直接拒绝；empty prefix limit=1 lookahead seq=2；续页
     `prefix=&limit=2&cursor=...` 返回 b.c complete seq=1/probes=2/accessed=3
     （cursor 存在不套用缺省 probes 等式，误用缺省上下文会因 2!=1 被拒），
     协调 seq→2 被拒；非空 `prefix=a&limit=2` 1 行 complete seq=2/probes=2
     保留合法正控。
  7. `test_real_git_normal_builder_control_escape_cursor_amplification_posix`：
     POSIX-only 真实 Git/正常 builder（无 SQLite 注入，raw SQLite 2 行均
     `path_key=path`，raw Git ls-tree 校验）：7 层 232-byte 目录、prefix
     1631 bytes、a.c/b.c 路径 1634 bytes 各含 1610 个 U+0001；真实固定代 TCP
     GET limit=1 返回 HTTP 200/truncated=true 并发出 canonical >32 KiB
     next_cursor（输出 schema/helper 接受结构/绑定，且与独立 oracle exact
     bytes 一致）；原样带该 cursor 请求下一页返回 400 `invalid_cursor` 且
     文案含 too long（既有生产缺陷如实报告，不误称可回放）。Windows NTFS
     拒绝控制字节文件名，明确 skip；Linux CI 运行。
  既有回归：`crates/xref-server/tests/file_prefix_cursor.rs` 3 项真实 HTTP
  （oracle/旧 pin+错前缀/300 文件 10 页 bounded seek + metadata_rows_read=0）；
  `crates/xref-index/tests/tree_index.rs`
  `path_prefix_cursor_deep_pages_seek_in_log_and_do_not_rescan_prefix` 10k/100k
  规模 gate；以及 server `api_v1`/`file_basename*`/`file_prefix_cursor`、
  retained files-prefix、index tree_index、CLI 既有测试回归（见交付评论）。
  复现：
  `XREF_BIN=target/release/xref.exe python tools/test_api_v1_schema.py FilesPrefixContractHttpSchemaTest -v`、
  `cargo test -p xref-server --test file_prefix_cursor -- --nocapture`、
  `cargo test -p xref-index --test tree_index path_prefix_cursor -- --nocapture`。

**Web 显式「Path prefix」模式（#98 首屏 + #99 手动 Load more，`web/src/main.ts` / `index.html` / `style.css`）**：
纯前端复用 `GET /api/v1/files/prefix` 首屏（#98）并增加该模式显式手动
`Load more`（#99）；不改 File path 子串、Full、Exact filename（#88）、Filename
prefix（#91）或 #97 输入建议；无后端/新 API、自动补全、自动预取、自动滚动、
总数、模糊匹配或跨项目改动。
- **门禁**：`#search-mode` 新增独立 option `id="search-mode-path-prefix"`
  `value="path-prefix"` 标签 `Path prefix`，初始 `disabled hidden`；仅当
  `capabilities.endpoints` 数组包含 `/api/v1/files/prefix` 才启用显示（按票面
  明确检查 endpoints，不依赖 features 位）。能力缺失时选项隐藏且直接访问
  `?q=...&mode=path-prefix` 显示 `.path-prefix-unavailable`（含缺少
  `/api/v1/files/prefix` 与不 fallback 说明），**零请求**且不降级到 File path
  子串。
- **显式首屏提交**：只发 `snapshot_id` 与 `prefix` 两参数，使用服务端默认页长
  （**不带 `limit`、`cursor`、`after`、`basename`、`path`、预算**）；`prefix`
  一次 `encodeURIComponent`，原文不 trim、不自动补目录边界 `/`、不做 Unicode
  归一化、`+%_` 等按字面普通字符。空输入不发请求/不自动扫全仓；无每键自动补全。
- **pin 与历史**：显式提交把请求前捕获的 `requestPin` 写入 URL/history：
  `?q=<原文>&mode=path-prefix&snapshot_id=<requestPin>`；打开结果使用该响应的
  固定 `snapshot_id`（`openFile(snapshot: res.snapshot_id)`）。旧 pin 在别代
  服务器重开/reload/Back 走既有 pinned unavailable 分支：可见不可用提示、零
  path-prefix/当前代数据请求、不回落 CURRENT；同代直接链接/Back/Forward 恢复
  字面输入与结果。
- **首屏显示**：按 #74 响应原顺序显示完整路径 `.path-prefix-hit .tx`（raw
  full-path `starts_with`，不本地重排/过滤/去重，`.ln` 仅 lang，不渲染 `work`
  诊断）。空结果显示 `.path-prefix-empty`；400 显示 `.path-prefix-error`
  （`data-http-status=400`/`data-error-code=bad_request`，文本
  `Invalid path prefix (400 bad_request): ...`）；409/响应错 pin 显示
  `snapshot_mismatch` + 不 fallback 文案并沿用全局 snapshot error/Reload；
  500 internal 明确失败；均不 fallback 到 `/api/v1/files` 或 `/api/v1/search`。
- **#99 手动续页（仅 Path prefix）**：`next_cursor` 存在时显示
  `.path-prefix-more` 按钮（`Load more`，meta 标 `more available`）；**不自动
  请求/预取/滚动，不显示游标值，不声称完整**。点击一次仅发
  `snapshot_id`（**首屏响应 pin**）+ **首屏捕获的原始 `prefix`**（不取当前输入
  框草稿值；一次 `encodeURIComponent`、不 trim/不补 `/`/不归一化）+ `cursor`
  （上页内存 `next_cursor`）三个参数，保持默认页长（无 `limit`/其它参数）。
  游标只留内存：不进 URL/history、不显示；刷新/Back/Forward 仍只恢复首屏。
  原序追加、保留已有行、不本地重排/去重；按钮 in-flight 用
  `aria-disabled`/`aria-busy` 保持可聚焦并忽略重复/并发点击（`consumedCursors`
  拒绝重复游标），成功后把 `next_cursor` 换为新值，不重复追加同一页。
  新查询、模式变化、文件打开、目录/历史导航均递增独立 session/请求序号并捕获
  query/mode/pin/epoch/prefix，晚到响应不得追加到新列表。续页 409（错代）、
  400 invalid cursor、本地游标校验失败（重复/缺失/complete 冲突）或暂时失败
  保留既有行与焦点，显示 `.path-prefix-more-error` 并说明保持已有结果，不自动
  从头重试、不切换快照、不回落 CURRENT、不把失败标为末页；409 后按钮保持
  聚焦但标 `Reload required`/`aria-disabled`，后续激活零旧 pin 请求。只有
  `next_cursor` 为空才隐藏按钮并显示 `.path-prefix-end` `No more matches.`
  （meta `no more matches`；仅当按钮当时持有焦点才把焦点交给状态区，不抢用户
  已移走的焦点）。门禁继承 #98：续页用首屏响应 pin，视图固定 pin 不可用或与
  loaded snapshot 不一致时零请求、不回落 CURRENT。
- **失效同步收尾（#99 P2）**：`invalidatePathPrefixSearch()` 统一调用
  `retirePathPrefixView()`。当旧 Path prefix 结果 DOM 仍可见（如清空草稿切
  模式后原结果保留）时，同步移除 `.path-prefix-more`（包括 in-flight
  `Loading…`/`aria-busy`/`aria-disabled`）、移除旧 `.path-prefix-more-error`、
  把 meta 从 `more available` 改为 `search inactive`，并显示
  `.path-prefix-inactive`（“no longer active for Load more. Submit a new Path
  prefix search to continue.”）；若被移除按钮当时持有焦点则把焦点交给该状态
  （不掉到 `<body>`），未持焦则不抢焦点。模式切换、文件打开、目录/历史导航、
  bootstrap 等所有失效路径都经过该出口，旧响应仍由
  `isCurrentPathPrefixState` 丢弃；重新提交首屏后恢复正常续页。
- **首屏在途取消（#99 P2-2）**：`runSearch` 为 Path prefix 首屏持有独立
  `activePathPrefixFirstPage` token（requestId/epoch/query/pin/placeholder），
  `invalidatePathPrefixSearch()` 同步取消该 token 并把仍在 DOM 的
  `Searching…` 占位替换为 `.path-prefix-inactive`（“This Path prefix search is
  no longer active. Submit a new Path prefix search to continue.”）。空草稿
  切出/切回不调用 `runSearch` 也会失效；晚到首屏响应的 `isStale` 检查 token
  不匹配而丢弃，不在 Full 等新模式下渲染旧结果或创建续页会话；只有显式重提
  才创建新首屏请求。该取消只覆盖 Path prefix 首屏 token，不触碰 Full/Exact/
  Filename prefix 等其它模式自己的在途请求；已渲染首屏由
  `retirePathPrefixView` 处理，续页由 session/request 序号处理。
- **输入建议（#100，仅 Path prefix）**：独立 `#path-prefix-suggestions` 列表
  （`.path-prefix-suggestion`），不改 API/索引/排序，不做符号/模糊/子串建议。
  - **门禁**：仅 `filePathPrefixCapability`（`capabilities.endpoints` 包含
    `/api/v1/files/prefix`）、`searchModeEl` 为 `path-prefix`、输入框聚焦、
    `!searchImeComposing`、`pin` 非空且等于 loaded snapshot、`effectiveViewPinnedSnapshot() === pin`
    （`viewPinnedSnapshotUnavailable` 或视图 pin ≠ loaded pin 时零请求、不拿
    loaded pin 顶替）、`!snapshotErrorShown`、合法前缀时启用。合法前缀 =
    非空、UTF-8 字节 ≤4096、`encodeURIComponent` 可编码；允许 `/`、空格、
    中文、字面 `+%_`，不 trim、不自动补 `/`、不做 Unicode 归一化。空输入与
    超长/非法前缀（如 4097 字节、1366 个中文=4098 字节）不发请求。
  - **请求与响应**：~250ms 防抖（`PATH_PREFIX_SUGGESTION_DEBOUNCE_MS=250`）、
    最多 8 项；独立 `pathPrefixSuggestionSeq` + 捕获 prefix/pin/epoch/seq，一次连续输入
    至多一次请求；只发 `GET /api/v1/files/prefix?snapshot_id=…&prefix=…&limit=8`
    三参数（`prefix` 一次编码、无 cursor/其它参数），响应 `next_cursor` 被忽略、
    不自动续页/不显示游标；按 #74 返回顺序显示完整路径（最多 8 项，空结果隐藏），
    不本地重排/过滤；显示不改变 #74/空响应之外任何内容。
  - **零副作用/共存**：独立 suggestion seq；不递增 `searchRequestSeq`/`viewEpoch`/
    `detailEpoch`、不写 URL/history、不改 stats、已提交结果或 #99 续页状态
    （prefix/游标/按钮焦点/已追加行不动）；草稿变化不替换已提交结果的原始
    prefix。未选中建议时 Enter 保持 #98 两参数普通提交（无 limit/cursor）；
    方向键移动 active；Enter 仅在显式选中建议时按响应 pin 打开文件，鼠标点击
    同样用响应 pin；Esc 关闭不提交，Tab 不拦截；选中建议的 Enter 使用
    `suggestionEnterConsumed` 标记拥有同一按住按键的 `repeat=true` keydown，
    重复事件被消费（`preventDefault`）而不会落到 `doSearch` 覆盖慢文件打开，
    keyup 或下一次非 repeat keydown 清除，松开后重新按 `repeat=false` Enter
    仍按既有规则提交（#97 basename 建议同构同修；不全局忽略其它模式 repeat
    Enter，不改变 IME 短路）；IME 合成中不发建议、不劫持
    Enter/方向键（读取维护的 `searchImeComposing` 并兼容 `isComposing`/
    `keyCode=229`），compositionend+input 合并为一轮防抖。
  - **失效与错误**：切模式、输入变化、失焦、打开文件、目录/历史导航、pin 变更
    （`clearXref`/`showPinnedSnapshotUnavailable`/`showSnapshotError`/
    `applyUrlState`/模式 change/input/composition/focusout 等）撤回建议并丢弃
    晚到响应；409/错响应 pin/500/网络错误只在 `.path-prefix-suggestion-error`
    （`data-http-status`/`data-error-code`，`role=status`）显示，不自动重试、
    不回落 CURRENT、不改历史，不污染已提交列表、焦点、stats 或 #99 续页状态；
    建议请求不使在途显式搜索失效。
- **竞态**：首屏沿用 `searchRequestSeq` + 捕获 query/mode/pin/epoch；续页使用
  独立 `pathPrefixSessionSeq`/`pathPrefixRequestSeq` + 捕获 prefix/pin/epoch，
  与 #97 视图 pin 状态一致；晚到首屏/续页响应在 query/mode/snapshot/file/导航
  变化后全部丢弃；不改变其它搜索模式。
- **共用固定模式提交门禁**：`runSearch` 的 `isPinnedSearchMode`（#88 Exact
  filename / #91 Filename prefix / #98 Path prefix）在入口检查
  `viewPinnedSnapshotMatchesLoaded()`；当 history 恢复的视图固定 pin 不可用或
  与 loaded snapshot 不一致时，普通 Enter/提交直接拒绝（保留现有提示/URL/历史、
  零请求、不隐式迁移到当前代）；同代有效固定 pin 与未固定 pin 正常浏览照常
  提交；Full/File path 等不固定模式行为不变。
- **测试**：`web/tests/xref-nav.spec.ts` 现有 6 项 Path prefix 首屏/门禁
  hermetic（严格两参数/default 页长/字面一次编码/顺序完整路径/`next_cursor`
  显示手动入口但不自动请求且不泄露 cursor/空结果；`endpoints` 缺失门禁与深
  链接零请求无降级；pinned 提交/响应 pin 打开/Back/旧 pin 不可用零请求；
  空/400/409/错响应 pin/500 状态无 fallback；延迟响应跨 query/mode/file；嵌套
  base 含续页）及 3 项共用固定模式历史提交门禁测试（`pinned search mode
  basename` / `basename-prefix` / `path-prefix rejects Enter on unavailable
  history snapshot and resumes after forward`）。#99 新增 9 项 hermetic：
  `path prefix manual Load more sends cursor with the captured prefix and pin,
  appends in order, and hands focus to terminal status`（三页原序/捕获 prefix
  不被输入框草稿替换/三参数/无 limit/键盘 Enter/焦点交末页状态/三页无 cursor
  泄露/末页无按钮）、`path prefix Load more ignores repeated clicks while a
  cursor is in flight and advances only once`（并发重复点击同页只请求一次，
  下一点击消费新游标）、`path prefix Load more keeps rows and focus on 500 and
  invalid cursor without fallback, restart or terminal state`（暂时失败/400
  保留行+焦点+可重试、不自动从头、不标末页、无 fallback）、`path prefix
  delayed Load more responses are dropped after query, mode, file, and history
  changes`（四类切换丢弃晚响应；Back/Forward 只恢复首屏）、`path prefix Load
  more keeps the first-page response pin and unavailable old pins do not fall
  back or auto-retry`（续页固定首屏 pin；409 旧 pin 保留行+提示+焦点，标
  Reload required 后零请求；旧 pinned URL 零请求/无续页控件）、`path prefix
  invalidation removes stale Load more and more-available meta on empty-draft
  mode switches and recovers after resubmit`（清空草稿切出/切回 Full/Path
  prefix：旧 Load more 移除、meta 改 `search inactive`、`.path-prefix-inactive`
  可见且无按钮、无请求；重新提交恢复按钮与续页）、`path prefix invalidation
  during in-flight Load more clears Loading, hands focus to inactive status,
  and drops late pages across mode, file, directory and history changes`
  （在途续页遇空草稿切模式清掉 `Loading…` 并把按钮焦点交给 inactive 状态、
  旧响应不追加、重新提交恢复续页；打开文件/目录历史 Back/历史 Back-Forward
  都不留 Loading/失效按钮，恢复首屏正常 Load more）、`path prefix
  first-page response is dropped after switching away or back with an
  empty draft and only explicit resubmit revives results`（首屏在途切出或空
  草稿切出再切回后释放响应：`Searching…` 清除、`.path-prefix-inactive` 显示、
  无旧结果/Load more/meta/新请求；只有显式重提才加载首屏并恢复续页）、`path
  prefix first-page invalidation does not cancel an unrelated in-flight Full
  search`（Path prefix 首屏失效不取消 Full 自身在途请求，Full 结果仍正常
  提交）。#100 新增 10 项 hermetic：`path prefix suggestions debounce, encode
  literal prefix with limit=8, preserve #74 order and have no side effects`
  （250ms 连续输入至多一次/严格三参数 limit=8/字面一次编码/顺序完整路径/
  next_cursor 忽略不续页不泄露/被动无 URL/history/results/stats 副作用/Esc）；
  `path prefix suggestions reject invalid and overlong prefixes and unavailable
  pins without requests`（空/4097 字节/1366 中文零请求，4096 字节边界与
  `/`/中文/空格/字面 +%_ 合法；bootstrap 不可用旧 pin 零请求不回落）；
  `path prefix suggestions are gated by endpoints capability and deep links
  stay passive`；`path prefix suggestions stay disabled on a history-restored
  unavailable pinned snapshot and resume after forward, without deep-link auto
  suggestions`；`path prefix suggestions IME composition cancels pending and
  in-flight requests and ignores composition keys while searchImeComposing
  stays active`（pending/在途取消、组词键与维护态 keyCode13/40 劫持防护、
  compositionend 恢复、普通 Enter 恢复 #98）；`path prefix suggestions
  keyboard selection, click, plain Enter, Tab and Esc semantics`；`path prefix
  suggestions do not replace committed #99 prefix, cursor, appended rows or
  button state`（草稿建议不影响已提交 prefix/游标/已追加行/Load more，Esc 后
  续页仍三参数用原始 prefix）；`path prefix suggestions empty, 409, wrong
  response pin and 500 have no side effects, fallback or retry`（空/409/错响应
  pin/500 仅建议区错误、不重试/不回落/不改历史/stats/已提交列表/#99 续页焦点）；
  `path prefix suggestions drop delayed out-of-order responses and retract on
  input, blur, mode, file and history changes`；`path prefix suggestions do not
  invalidate an in-flight explicit search or change committed view`、`path
  prefix suggestion selection Enter ignores repeated keydown until release and
  fresh Enter still submits`（慢文件 gate：初始选中 Enter + 同按键 repeat
  keydown 仅 1 个文件请求/零显式搜索/最终文件与 URL 匹配；keyup 后新鲜 Enter
  正常 #98 提交）、`filename prefix suggestion selection Enter ignores repeated
  keydown and next non-repeat keydown clears the guard`（#97 同构慢文件重复
  Enter 不通到显式 #91；无 keyup 时下一非 repeat keydown 清除，新鲜 Enter
  正常提交）。全套 `npm run test:ui` **206 passed**（含 #88/#91/#97/File
  path/Full 既有回归）。
  `web/tests/file-path-prefix-real.e2e.ts` 现有 5 项真实 Git + 实际 TCP
  `xref serve` + Chromium：#98 原 2 项（`src/al` 首屏对拍 #74 且不命中
  `vendor/src/alpha.c`、File path 子串仍找到 vendor；中文/空格字面 `+%_`；
  K=20/21 边界；空；A/B 固定代 pin 隔离、旧 pin 不可用零请求、响应 pin 打开）
  + #99 新增 3 项：`path prefix manual Load more matches #74 baseline across
  three pages with captured prefix, repeated clicks and terminal focus`（genA
  `paged/` 45 文件=20+20+5 三页逐项对拍 #74 基线，含重名文件 `paged/a|b/fileNN.c`
  与中文/空格/字面 `%_`；草稿输入不改 prefix；续页三参数无 limit；拦截第三页
  时重复键盘/点击只发一次；键盘 Enter 到末页隐藏按钮并交焦 `.path-prefix-end`；
  cursor 不进 DOM/URL/history）、`delayed path-prefix Load more responses are
  dropped after query, mode, file and history changes on real HTTP`（真实 HTTP
  下新查询/模式切换/打开文件/Back-Forward 晚响应丢弃，Back/Forward 只恢复首屏）、
  `old-generation Load more failure keeps loaded rows and focus without
  fallback or automatic restart`（genA 已加载 40 后把续页发到真实 genB 得 409
  `snapshot_mismatch`，保留 40 行+按钮焦点+错误提示，不回落 genB/CURRENT，不
  自动重试，409 后再次激活零请求）。#100 新增真实文件
  `web/tests/file-path-prefix-suggestions-real.e2e.ts` 2 项（真实 Git 双代 +
  实际 TCP `xref serve` + Chromium）：`path prefix suggestions match #74
  limit=8 baseline for duplicate/literal paths and preserve keyboard/click/plain
  Enter semantics`（同代 #74 `limit=8` 完整 8 项顺序对拍，含重名
  `mix/dup.c`+`mix/sub/dup.c`、中文/空格/字面 `+%_`；`many/` 9 项命中仅显示 8
  项且 `next_cursor` 不泄露/不自动续页；键盘/点击按响应 pin 打开；普通 Enter
  #98 两参数无 limit 返回完整 9 行；deep link 无自动建议）与 `two fixed
  generations keep suggestion pins isolated and unavailable pins or missing
  capability send zero requests`（A/B `gen/` 建议顺序对拍、请求 pin 各代不串；
  serverB 上旧 pin genA 深链接输入零建议请求；capabilities 移除
  `/api/v1/files/prefix` 后 option disabled/hidden、深链接输入零请求）。
  real e2e 实跑 21 项通过（path prefix suggestions 2 + path prefix 5 + #88 6 +
  #91 6 + #97 2）；`npm run test:build-base` 通过。复现：
  `cd web && npm run test:ui` 与
  `cd web && XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts file-path-prefix-suggestions-real.e2e.ts file-path-prefix-real.e2e.ts file-basename-prefix-real.e2e.ts file-basename-prefix-suggestions-real.e2e.ts file-basename-real.e2e.ts`。

## 8.2 `GET /api/v1/files/basename`（#87 精确 basename Top-K）

独立只读路由，复用已验收的 #86 `Searcher::file_basename_top_k`；不改变现有
`/api/v1/files`（substring/offset）与 `/api/v1/files/prefix`（#74）的参数、
排序、响应字段或兼容性。不做 Web、MCP、续页、总数、模糊、大小写折叠或
Unicode 归一化，也不新增全表扫描、重排、SQL 元数据读取或磁盘索引。

**请求**：必填 `snapshot_id`（必须等于当前已加载快照）与 `basename`（最后
一个路径段的字面文件名），可选 `limit`（默认 20，上限 100），#300 起可选
显式 `mount` selector（缺省保持原未筛选路径与响应不变）。

- **严格 query 白名单与一次编码**：只放行 `snapshot_id`、`basename`、`limit`
  与显式可选 `mount`；key 与 value 都严格 percent-decode + 有效 UTF-8 校验，
  且只判定不写回（由通用 extractor 对 `basename`/`mount` 做唯一一次 URL 解码，
  不二次解码）。未知/预算参数（含 percent-encoded key，如 `offset`、`cursor`、
  `prefix`、`path`、`max_limit`）、重复 decoded key（含编码变体）、畸形 `%` 与
  非法 UTF-8 一律 typed `400 bad_request`。中文、空格、字面 `%`、`_`、`*` 由
  客户端编码一次后按字面值匹配（例如字面 `%` 编为 `%25`，字面 `_` 可为 `_`
  或 `%5F`，`*` 不是通配符）；`basename` 中 `+` 经 form 解码为空格，字面 `+`
  需 `%2B`；`mount` 同样 raw `+`→空格、`%2B`→字面 `+`、`%25`→字面 `%`、
  Unicode 百分号编码一次，无二次解码。
- **必填/非法 basename 与 pin**：缺或空 `snapshot_id` 为 `400 bad_request`；
  `snapshot_id` 与当前已加载快照不一致（含旧 pin）为 `409 snapshot_mismatch`，
  绝不打开/切换 index、不回落 CURRENT 或请求 pin 指定代；请求不使用
  `Searcher::open` 或任何工作树/CURRENT 读取。`basename` 缺失/空串、含 `/`
  或 `\`、含 NUL、超过 4096 字节均由 #86 库层同一判据拒绝并映射为 typed
  `400 bad_request`；adapter 不另写或放宽一套 basename 校验。错 pin 在严格
  query 编码校验之后、limit 与 basename 校验之前返回 409。
- **严格 limit**：与 #84 `page_size` 同口径，值必须是十进制数字且 `1..=100`；
  缺省为 `20`，`0`、`101`、非数字、空、`+1`（含 `%2B1`）、小数、负数、溢出
  和重复 key 都是 `400 bad_request`，**绝不 clamp**。

**显式可选 `mount` selector（#300，仅 HTTP）**：

- `mount` 参数出现（包括空值、编码变体 `m%6Funt`）时，必须字面非空、是固定快照
  `workspace_repositories.repositories[].mount` 中一个规范相对 mount 的精确身份；
  仅一次 form/percent decode（`+`→空格、`%2B`→字面 `+`、`%25`→字面 `%`、
  Unicode 百分号编码），不 trim、不做 Unicode 规范化或大小写重写、不解析
  project name/glob/regex/子目录。合法空格、Unicode、NFC/NFD、`+`、字面 `%`
  均可精确选择。
- 现有 required exact `snapshot_id` 语义不变：缺/空 `snapshot_id` 仍为 400
  `bad_request`；任何非空 wrong/padded/`CURRENT`/旧代 pin 为既有 409
  `snapshot_mismatch`，且错 pin 优先于 mount selector 语义（即使 mount 为空、
  非法、未知或 limit/basename 也非法）；不读 `CURRENT`、不跨代 fallback、不
  静默忽略 `mount`、绝不把 scoped 请求降级为 unscoped。
- 共享 HTTP core 直接调用 #278 `Searcher::file_basename_top_k_in_mount(
  snapshot_id, mount, basename, Some(limit))`（非 HTTP 全局 Top-K 后置过滤），
  不重排、不扫描全 bucket、不读源文件/Git/工作树、不新增磁盘格式或源内容读取。
  校验顺序沿 #278：显式 pin → selector/catalog/selection → limit → basename；
  空/非规范 mount、未知/未捕获 mount 与 catalog 错误先于 limit/basename 校验
  （HTTP 原始 query 结构/重复/畸形编码错误仍按既有路由约定最先返回 400）。
- typed 错误映射沿 #273 闭合 error envelope 与固定安全 message（不回显
  selector、宿主路径或 manifest metadata 内部内容）：

| 条件 | HTTP status | code |
|---|---|---|
| 未知/重复 decoded key（含编码变体）、畸形 percent/UTF-8、空/非规范 mount、缺/空 pin、limit/basename 非法 | 400 | `bad_request` |
| 未知 mount 或 mount 不在捕获的 `selected_mounts` 内 | 404 | `not_found` |
| 快照无显式 workspace mount catalog（普通单仓/legacy/unknown） | 409 | `mount_search_catalog_unavailable` |
| catalog/selection 元数据畸形/不支持/无法安全判断归属 | 409 | `mount_search_catalog_unsupported` |
| 显式 `snapshot_id` 非空但不精确匹配（含 `CURRENT`/旧代/padded） | 409 | `snapshot_mismatch` |

  空/非规范 mount 的固定 message 为 `mount selector must be a non-empty
  normalized workspace-relative mount identity`；catalog unavailable/unsupported
  的固定 message/status/code 与 `GET /api/v1/search?mount=` 相同（#273 口径）；
  catalog 不可用/不支持/未知/未捕获的 typed 错误只携带实际 selector binary
  search probe 计数（在库层 typed error/内部字段，不写入 HTTP error envelope）。
- 默认 router 与既有 opt-in retained 固定代 adapter 共用同一
  `V1FilesBasename`/`validate_files_basename_query_parameters`/
  `v1_files_basename_in` 与共享固定读者/lease/admission/error/status 语义；
  retained 仍只选择驻留固定 generation（错误 pin 409 `snapshot_mismatch` 在
  admission 前拒绝，不冷加载/不回落 default/不读 `CURRENT`）。未启用/旧服务
  不新增 capability 位：`features.file_basename_top_k=true`、
  `basename_limit_default/max`、默认 37 endpoints / 35 features / 76 limits
  保持不变；旧 server 不支持 `mount` 时仍按严格白名单拒绝，客户端应按该能力/
  接口契约使用，不假定旧进程支持。

**返回（200）**：

- **未带 `mount`（默认路径，schema 完全不变）**：仅以下 5 个顶层字段：
  - `snapshot_id`：实际已加载快照 pin；
  - `basename`：回显请求的字面 basename；
  - `limit`：生效 limit（默认 20 或请求值）；
  - `files[]`：按完整规范化路径字节序升序的精确同名条目，字段为
    `{path, lang, size, mtime}`（与 `/api/v1/files`、`/api/v1/files/prefix`
    条目形状一致，不暴露内部 `file_id`）；
  - `truncated`：当且仅当还存在至少第 K+1 个精确同名候选时为 `true`（#86 的
    一次 lookahead 决定）；不返回 total、续页 cursor、complete 或内部诊断字段
    `work`（`bucket_lookups`/`candidate_entries_accessed`/`path_comparisons`）。
- **显式 `mount`（#300 opt-in 契约）**：闭合 7 顶层字段
  `snapshot_id`、`mount`、`basename`、`limit`、`files`、`truncated`、`work`：
  - `snapshot_id`、`basename`、`limit`、`files[]`、`truncated` 语义同上（仅
    mount-owned 候选；`truncated` 由单个 scoped K+1 lookahead 决定）；
  - `mount`：回显请求的精确 canonical mount 字面值（不 trim/不归一化）；
  - `work`：直接透传 #278 `BasenameMountTopKWork` 的闭合 8 字段（HTTP 不重新
    计算）：`algorithm="sorted_basename_mount_bucket_lookup"`、
    `selector_validation_probes`（真实 mount identity binary-search 比较次数，
    成功查询 >=1；full catalog 至多 `floor(log2 M)+1`，显式 capture selection
    为 selected+catalog 两次搜索之和）、`mount_scope_lookups=1`（含 no-hit）、
    `bucket_lookups=1`（含 no-hit）、`ownership_checks=0`（ownership 在加载期
    一次性解析）、`candidate_entries_accessed`（实际读取 scoped 行数，含单个
    K+1 lookahead，恒 `<= limit+1`；`truncated=true` 时恰为 `limit+1`，
    `truncated=false` 时等于 `entries_returned`）、`path_comparisons=0`（scoped
    bucket 加载期预排序）、`entries_returned=len(files)`。不返回 `file_id`、
    total、cursor/next_cursor、complete；即使 global unscoped Top-K 全被其他
    mount 占满，scoped 仍返回该 mount 的真实 Top-K。
  - 不宣称 Android17 性能结论：真实 Android17 #280 原产物测量仍阻断。

**HTTP 方法语义**：本路由只接受 `GET`；`HEAD` 被显式拒绝为
`405 Method Not Allowed` + `Allow: GET`，且响应体为空、不执行 query 参数
提取或 handler 查询、零副作用；随后 GET 仍返回相同结果。选择显式 405 而
不是 axum 默认 HEAD→GET 自动回退，使方法契约与 #84 一致且不依赖隐式行为。

**Capabilities**：`endpoints` 包含 `/api/v1/files/basename`，
`features.file_basename_top_k=true`，`limits.basename_limit_default=20`、
`limits.basename_limit_max=100`；#300 不新增 capability feature/limit key，
默认 37 endpoints / 35 features / 76 limits 不变，旧 HTTP 能力保持诚实。

**Web 显式「精确文件名」模式（#88，`web/src/main.ts` / `style.css` / `index.html`）**：
仅在 `capabilities.features.file_basename_top_k === true` 时启用并显示下拉选项；
未启用时选项 disabled+hidden，直接访问 `?q=...&mode=basename` 显示明确的
`.basename-unavailable` 提示（声明缺少 capability、无回退），**不发任何**
`/api/v1/files/basename`、`/api/v1/files` 或 `/api/v1/search` 请求，也不静默
回落 substring/full-text。显式提交时只发送 #87 白名单的 `snapshot_id` 与
`basename`（默认 limit 省略、无 path/prefix/offset/cursor/预算字段），`basename`
用 `encodeURIComponent` 仅编码一次；不 trim、不拆词、不转大小写、不做 Unicode
归一化、不解释 `%`/`_`/`*`（中文、空格、字面 `%`/`_` 与非法输入均按原样发给
API，400 由前端 `.basename-error` 显示服务端错误文本）。返回条目按 API 顺序
逐项渲染完整路径（`.basename-hit`，无本地排序、无 `file_id`），`truncated=true`
显示 `.basename-truncated` 说明且**不显示 Load more/分页按钮**；空结果为
`.loading` 空状态。搜索使用独立请求序号 + 捕获 query/mode/pin/epoch，晚到的
旧查询/模式/pin/文件响应不会覆盖当前视图；409 `snapshot_mismatch`（或 200
携带错 pin）显示明确错误与“不回落当前快照”，并沿用全局 Reload 状态；打开结果
使用该响应的固定 `snapshot_id`（文件请求显式带该 pin）。Exact filename 模式
的显式提交将**请求前捕获的 `requestPin`** 写入 URL/history：
`?q=<原文字面值>&mode=basename&snapshot_id=<requestPin>`，不会擦掉原本固定的
pin；其他模式（Full/File 等）的 URL 记录语义保持既有行为不变（不新增 pin）。
启动/分享/Back 读到 `mode=basename` 与 `snapshot_id=A` 时按既有 pinned rule
处理：服务仍加载 A 时正常恢复输入与结果；服务已换成 B（或 Back 到旧 pin 历史
记录）时显示 pinned snapshot unavailable / 拒绝旧 pin，**不发 basename 请求、
不返回 B 的行**，绝不回落 CURRENT。不新增自动补全或每键请求。默认 Full 与
File path（substring + limit/offset 分页）行为、请求与兼容性不变。

**Web 精确文件名的显式 mount selector（#302，`web/src/main.ts` / `style.css` / 测试）**：
仅复用既有 `capabilities.features.file_basename_top_k === true` 与 pinned
`GET /api/v1/workspace?snapshot_id=<pin>` catalog discovery（literal
`snapshot_id`/`generation`、规范非空 literal mount、subset 只取实际捕获
`selection.selected_mounts`、同名 project 显示为 `mount — name` 且 option value
为精确 mount），不新增 capability/key、不猜项目名或路径、不在前端 post-filter
或额外 search。默认 `All mounts` 继续原五字段 unscoped 请求、渲染、URL/history
与结果打开行为不变。只有用户显式选择才在既有 `GET /api/v1/files/basename`
上增加 raw `mount=<literal once encodeURIComponent>` 与 exact `snapshot_id`
（仍无 limit/path/prefix/offset/cursor/预算字段，无自动续页/重试/重排）。
显式 scoped 请求的 7 字段响应在渲染前原子校验：闭合 7 顶层字段
`snapshot_id/mount/basename/limit/files/truncated/work`；exact mount/pin/basename
echo；`limit=20`（1..100 有效值）；闭合 4 字段 files rows
`path/lang/size/mtime`；严格全文路径 UTF-8 字节非降序、末段 literal basename、
最长段边界已知 catalog/selection ownership、空/truncated/K+1 耦合；闭合 8 字段
work 固定 `algorithm="sorted_basename_mount_bucket_lookup"`、
`mount_scope_lookups=1`、`bucket_lookups=1`、`ownership_checks=0`、
`path_comparisons=0`、`candidate_entries_accessed <= limit+1` 且
`truncated ? limit+1 : len(files)`、`entries_returned=len(files)`，并保留真实
positive safe integer `selector_validation_probes` 与独立 binary-search probe
oracle（按已知排序 catalog，subset 时叠加一次 selected_mounts search，与
#300 Python helper 同口径；非零/篡改/错误边界均拒绝）。任何 malformed/旧
server 返回的 unscoped 5 字段 shape 或旧 server 400 拒绝 mount 参数都显示明确
`.basename-mount-error`（typed status/code，502 或 400）并保持用户 scope/URL，
**绝不**静默回落 unscoped 或渲染伪造行；只有显式 clear 才发一次 unscoped 请求。

生命周期与 Full #275 独立且四态：显式 All mounts（`selectedBasenameMount=null`）、
同步 pending（bootstrap/`applyUrlState` 在首个 await 前建立独立
`pendingBasenameMountScope` 并按 token/navigation epoch 绑定 literal mount/pin/
query/URL）、已验证 scoped、以及 unresolved（literal mount/pin/query/reason/
urlState/token 保留）。pending 期间 `.basename-mount-pending` 占位且 Enter/草稿
提交/空查询提交均零请求，catalog 完成后原子转 verified（原 query 恰发一次
scoped 请求）或 unresolved；迟到的 catalog/旧查询/旧 pin/模式/文件切换按
token/epoch 丢弃，不覆盖新意图。缺失/错误/未捕获/empty mount、无 catalog、
unsupported catalog、旧 pin 或 uncaptured subset 显示 role=alert
`.basename-mount-unavailable`，保留 URL/输入/原 query 且零请求；unresolved 下
Enter/草稿提交保留 prompt 且零请求，只有显式
`.basename-mount-unavailable-clear` `Search all mounts (unscoped)` 或选择
已验证 captured mount 才改变 scope（前者恰发一次 unscoped 请求）。scoped URL
记录 `?q=<literal>&mode=basename&mount=<literal>&snapshot_id=<pin>`，reload/
直接链接/Back/Forward 先验证 pin+catalog/selection；打开结果仅使用已验证响应
pin/scope（`.basename-scope`/`data-mount`，无 Load more），空/截断分别为
`.basename-mount-empty`/`.basename-truncated`。scoped 404/catalog 409 等运行期
错误显示 `.basename-mount-error` 及显式 clear；400/502 错误保持 scope/URL 且
Enter 只重试同一 scoped 请求。纯 welcome/无 q/显式 unscoped basename URL 对称
清理 basename pending/unresolved（并清显式 All 状态），旧 intent 不会悬挂或
复活；empty-query scoped 合法 URL 经 pending 验证后保留 URL，首个有效查询走
scoped。其他模式（basename-prefix、Full、File、path-prefix、symbol
prefix/substring/qualified）隐藏 selector、从不发送 `mount`、不显示 scope；
basename 已验证 scope 仅作为内存状态保留供显式返回 basename 模式（Full 另有
独立 scope），`mode!=basename&mount=...` 不携带/不泄漏 scope（Full 以外的
crafted mount URL 保持既有 `.search-mount-mode-note` 提示）。旧 server 无 mount
支持时的 400 或 5 字段 shape 均明确不可用/typed error，不静默 fallback。
不声称任何全树或 Android17 性能结论（#280 真实原产物测量仍阻断）。

测试：`web/tests/web-mount-basename.spec.ts` 10 项 hermetic（pinned workspace
mount 发现/All 五字段不变/显式 mount once 编码+URL/history/键盘点击打开；
同步 pending 前 Enter/草稿/切 File/迟到 catalog 与显式返回恢复；pending 未知
mount 变 unresolved 后 Enter 零请求与显式 clear 一次 unscoped；unknown/empty/
missing pin 零请求、模式历史保留与有效 mount 替换；plain catalog、uncaptured
subset、subset 双 probe oracle 正负控；旧 server 5 字段 shape/400、malformed
echo/pin/limit/path 顺序/归段/ownership/lang/truncation/work/probe 全矩阵拒绝与
有效截断/空正控；跨 Full/File/basename-prefix/path-prefix/symbol 各模式零泄漏与
Full 独立恢复；scoped URL 新提交/打开/Back 与换 pin reload 零请求；empty-query
scoped 验证与 Back 到纯 welcome 清 pending；延迟旧 query/mount/模式/文件响应
不覆盖新意图）。`web/tests/web-basename-mount-real.e2e.ts` 5 项真实 Git A/B
多 mount（同名 project、父 `a`/嵌套 `a/tools`/近邻 `a2`/非 Git 空格+`+`+`%`
mount、Unicode/空格/`+`/字面 `%2B`、NFC/NFD、BMP `z\uE000`+补充平面
`z\u{10000}` subset、脏工作树）+ 实际 TCP `xref serve` + Chromium：global
unscoped K=20 全落 `a` 但 scoped 目标仍返回真实 K，逐条对拍固定 HTTP 7 字段
JSON 与 raw `git ls-tree` 路径/size oracle（含 K-1/K/K+1/no-hit 与 work
`selector_validation_probes`），literal basename/mount once 编码，点击/键盘/
URL/Back、A/B 旧 pin 与脏工作树零泄漏；subset/Unicode subset/plain/unsupported
server 校验与显式 lifecycle；真实 workspace 延迟门控 pending 与真实 scoped
响应延迟竞态（控制延迟包装真实 TCP 响应）；明确标注的受控 old-server wrapper
（仅拦截 scoped 请求模拟旧 400 与真实 unscoped 5 字段 shape）零 fallback；
既有 unscoped exact basename、Full 独立 mount scope、basename-prefix/
path-prefix/File substring 回归。复现：`cd web && npm run test:ui` 与
`cd web && XREF_BIN=... npx playwright test -c playwright.real.config.ts
web-basename-mount-real.e2e.ts`。

测试：`web/tests/xref-nav.spec.ts` 新增 8 项 hermetic（严格 2 参数请求与一次
编码/完整路径/无 trim/大小写/Unicode/`%_*`、截断无 Load more/空/400/409/
错 pin、能力关闭直接链接零请求、响应 pin 打开与 Arrow/Tab/Enter/点击/Back/
直接链接、延迟旧响应跨 query/mode/file、原 Full/File offset 分页回归；
pinned Exact 搜索再次提交/历史 Back+Forward 保留捕获 requestPin、复制链接在
B 重开及打开结果后 Back 到换 B 的历史拒绝旧 pin 且零 exact 请求）；
`web/tests/file-basename-real.e2e.ts` 6 项真实 Git + 实际 TCP `xref serve` +
Chromium（双固定代 A/B pin 隔离与 HTTP #87 正控逐项对拍、中文/空格/字面
`%`/`_` 与重名/空/25 文件默认 K=20 截断、NFC/NFD 与大小写、点击/Arrow+Tab+
Enter、直接链接/Back、真实 capability 关闭与真实 pin 变化 409、延迟旧响应、
Full/File path `page_file_` 105 文件 offset=100 分页回归；真实 pinned 搜索新
提交 URL/历史保留 genA、A 上 Back 恢复、换 B 后 reload+Back 及原链接重开均
零 basename 请求且不显示 B 行）。复现：
`cd web && npm run test:ui` 与 `cd web && XREF_BIN=... npx playwright test -c playwright.real.config.ts file-basename-real.e2e.ts`。

**测试**（`crates/xref-server/tests/file_basename.rs` 2 项、
`crates/xref-cli/tests/file_basename_serve.rs` 2 项）：

- 真实 router (`file_basename.rs`)：真实临时快照含同名异目录
  `a/dup.c`/`b/dup.c`/`z/deep/dup.c`、大小写 `a/File.c`/`b/file.c`、NFC/NFD
  `u1/café.c`/`u2/cafe\u{0301}.c`、空格、字面 `%`/`_`/`*`（含 `double%25.c`/
  `double%.c` 与 `a%5Fb.c`/`%2A` 一次编码）、根文件；逐项对拍 #86
  `file_basename_top_k` oracle 的完整 JSON（顺序、字段、`truncated`、limit），
  覆盖 default/1/2/3/100、无命中、K/K+1、非法 basename 与 limit、未知/重复/
  畸形编码 key/value、错 pin 409 且不回落；验证响应无 `work`/`next_cursor`/
  `total`，HEAD 405 + `Allow: GET` 后 GET 不变，legacy `/api/v1/files` 与
  `/api/v1/files/prefix` 回归，CURRENT 与 generation 目录集合不变，
  capabilities endpoint/feature/limits。
- 高重名语料 512 个 `heavy/{i}/heavy.c`：在测试中直接断言 #86 库层 work
  （`bucket_lookups=1`、`path_comparisons=0`、`candidate_entries_accessed`
  恰为 `limit+1` = 21/101 而非 512，`entries_returned=limit`），并断言路由
  200 响应 `files`/`truncated`/limit 与 #86 oracle 逐项一致，证明路由复用有界
  库查询而不向响应暴露内部诊断。
- 真实 Git + 实际 TCP `xref serve` (`file_basename_serve.rs`)：两个固定代
  （A 与含 rename/删除/新增/内容变更的 B）分别以 `--snapshot` 起真实服务，
  A 服务在 B 发布并移动 CURRENT 后仍只返回 A 路径，B 服务只返回 B 路径；
  脏工作树和再发布 C 后二者仍只读固定快照，pin C/互用错 pin 均 409
  `snapshot_mismatch`；中文/空格、大小写、NFC/NFD、字面 `%`/`_`/`*` 一次
  编码、default/min/max、K/K+1、无命中、非法输入与 legacy 路由回归均对拍
  各自 generation 的 #86 库 oracle；实际 TCP HEAD 为 405 + `Allow: GET` 且
  空 body、随后 GET 结果不变，capabilities 声明完整；断言 generation 目录
  集合只来自测试主动构建的 A/B/C。复现：
  `cargo test -p xref-server --test file_basename -- --nocapture` 与
  `cargo test -p xref-cli --test file_basename_serve -- --nocapture`。

**显式 mount 测试（#300）**：`crates/xref-server/tests/file_basename_mount.rs`
3 项：
- 真实 `.repo` 多 mount Git A/B 固定 SHA（同名 project、父 `a`/嵌套 `a/tools`/
  近邻 `a2`/NFC `z café+100% 空格`/NFD `z cafe\u{0301}+50% 空格`）实际 TCP
  default router + 独立 raw `git ls-tree -r --long --full-tree` 路径/size
  oracle + #278 `BasenameMountTopKWork` 逐字段 oracle/独立 binary-search probe
  上界，覆盖 global unscoped K=20 全在 `a` 而 scoped 目标 K 正确、default/1/20/
  100 与恰 K/K+1/no-hit/leading zeros、每 mount 隔离、case/NFC/NFD/空格/`+`/
  `%`/`_`/`*` 字面 basename、一次解码 raw form/encoded key/双编码负控、A/B pin
  隔离与 `CURRENT` tombstone/脏工作树不漂移、subset 选中/未选/未知/unsupported/
  plain catalog 的 404/409 固定安全错误、错 pin 409 优先于 selector 与 limit/
  basename、重复/畸形/非法参数 400、HEAD 405+Allow GET 空 body/其它方法 405、
  legacy files/prefix/basename-prefix/capabilities 回归；响应闭集 7 字段与
  未 scope 5 字段 schema 不变。
- default/opt-in retained 固定代 adapter 同代逐字节 parity（A/B、mount、K 与
  basename）与负控（缺/空/dup/畸形 query 在 retained admission 前 400/409 零
  execution/queue；驻留 invalid/unknown mount 与 default 同 body parity；plain
  retained catalog unavailable 409；HEAD 405 零 admission；history sessions=0）。
- 合成 10,000 与 100,000 metadata（明确 synthetic SQLite rows 非真实 Git 全树）
  高重名 `shared.c`（其他 mount 预先填满 global K）实际 TCP query work 证明
  10k/100k 的 `candidate_entries_accessed` 对 K=1/20/100 恒为 `2/21/101`
  （`<= K+1`）、`mount_scope_lookups=1`、`bucket_lookups=1`、`ownership_checks=0`、
  `path_comparisons=0`、`entries_returned=K`、真实 `selector_validation_probes=1`
  且两规模 work 完全相同；不声称也不外推 Android17 #280 性能（真实原产物阻断
  不变）。复现：`cargo test -p xref-server --test file_basename_mount -- --nocapture`。
- `tools/test_api_v1_schema.py` 新增 `FileBasenameMountSchemaContractTest`（新
  Draft 2020-12 schema/helper 正负控/OpenAPI 契约，无 binary 可跑）与
  `FileBasenameMountHttpSchemaTest`（真实 `.repo` 多 mount + 实际 `xref serve`
  TCP A/B/subset/plain/unsupported、SQLite files-row + raw Git path/size +
  独立 binary-search probe oracle、独立 `check_file_basename_mount_data_semantics`
  正负控、global K 负控、一次性编码/错误/pin 优先级/legacy/capabilities 回归）。
  复现：`XREF_BIN=... python tools/test_api_v1_schema.py
  FileBasenameMountSchemaContractTest FileBasenameMountHttpSchemaTest -v`。

**机器可验契约（#229）**：既有 `GET /api/v1/files/basename` 的已实现行为
formalize 于 `docs/api/openapi-v1.yaml`（`operationId=getFilesBasename`，
OpenAPI 路径集 25→26，仅补既有路径，不改默认 HTTP 语义/生产 Rust/CLI/MCP/Web/
索引/retained 构造器/其它 endpoint/新增字段）、Draft 2020-12
`docs/api/schemas/file-basename-response.schema.json`（闭集 5 顶层字段
`snapshot_id,basename,limit,files,truncated` 与闭集 4 字段 files rows
`path,lang,size,mtime`，无 file_id/total/cursor/next_cursor/complete/work）
及 `tools/test_api_v1_schema.py` 的独立 `check_file_basename_data_semantics`
与 `FileBasenameContractHttpSchemaTest`。本地可证明不变量：`snapshot_id`
非空且为加载器最小 safe generation component（镜像
`segments::is_safe_component`：非 `.`/`..`、无 `/`/`\`/`:`/NUL；不 trim、
不加 OS 路径限制，合法加载的 LF/CR/空白 generation id 仍允许；请求解析/错 pin
409 不变），schema pattern 编码该最小 safe component，helper 另对
`snapshot_id` 与 opaque 字符串做 UTF-8 可编码校验（仅 helper 拒绝 Rust
`String`/SQLite UTF-8 无法表示的孤立 surrogate，合法 Unicode/控制符/NUL/空
metadata 不禁止）；`basename` 非空 UTF-8 末级路径段、无 NUL/`/`/`\`、<=4096
UTF-8 字节（schema maxLength 仅码点上界，helper 校验字节），不 trim/不折叠
大小写/不做 Unicode 归一化/不解释通配符，空格/中文/emoji/NFC/NFD/字面
`%`/`_`/`*`/`+`/`%2B` 按字面字节（一次 form 解码 raw `+`→空格，`%2B` 才是
字面 `+`，`%25` 字面 `%`，`%2525` 一次解码为 `%25` 非双重解码）；`limit`
默认 20，strict ASCII 十进制 1..=100，合法前导零含超长等值零串按数值解析回显，
不 clamp；files 每行 `path` 为已装载 SQLite `files.path` 原文（opaque 文本，
不臆造长度/CR/LF/NUL 限制），`lang` 为 SQLite `files.lang TEXT NOT NULL` opaque
文本（null 不可加载），`size` 是 `BasenameEntry.size: u64`（`Store::all_files`
将 SQLite INTEGER i64 强转 u64），schema/helper 允许完整 u64 0..=2^64-1（与
tree 响应一致，不同于 `/api/v1/files` 的 signed i64 FileSearchRow），`mtime`
为 signed i64 全范围；files 按完整存储路径 UTF-8 字节非降序排列（相等 full path
的行按内部 file id 排序且不暴露），`files.path` 非 UNIQUE（仅 `path_key`/`doc_id`
唯一，`Store::all_files` 不按 path 去重），可加载 SQLite metadata 可返回同 path
多行甚至完全相同的四字段 JSON 行，schema 无 `uniqueItems`、helper 不误拒；
每条 path 的最后一个 `/` 段与回显 basename 逐字节相等，`len(files)<=limit`，
`truncated=true ⇒ len(files)==limit`（非空），`len(files)<limit ⇒
truncated=false`，恰 `len==limit` 时本地允许 true/false（真实 K+1/恰 K 需
oracle）；context 可校验请求 raw pin/basename/effective K 与回显逐字节一致，
空 requested pin/非法 requested basename 拒绝，非空带空白/换行 pin 不 trim。
无 oracle 时不认证 SQLite `files` 行 provenance/availability、Git blob size、
捕获 metadata 或 K+1 真值；`expected_files`/`expected_truncated` 由独立 raw
SQLite `files` rows oracle（Python UTF-8 byte 末段过滤、独立 `path` 字节排序与
K+1 lookahead）与 raw Git `ls-tree -r -l -z`/原始 blob 对拍，真实 clean Git
A/B/C 语料（`rp_dup.c` 100→101→删 bucket_000 加 bucket_101；rename/内容变更
与捕获 mtime/size；大小写、NFC/NFD、空格、`+`/`%`/`_`、中文/emoji/根文件；
相邻非精确路径不命中；dirty 工作树/CURRENT tombstone 不漂移）与单独
**明确标注为合成注入、非真实 Git 源**的 SQLite `files` metadata（u64 max/
i64 min/max、SQLite -1→u64 max、opaque NUL/CRLF 路径与 lang、4096 字节
ASCII/多字节 basename 响应、字面 `*` 与尾随 LF basename）明确区分。真实 HTTP
覆盖 K1/20/99/100、exact-K/K+1/nohit、default、固定 pin、CURRENT/dirty、
严格 query/一次解码/encoded key/错 pin 优先级、缺/空 pin、long leading zeros、
4096/4097 UTF-8 byte、HEAD 405+Allow GET 空 body、其它方法 405、旧
`/api/v1/files`/`files/prefix`/`files/basename-prefix`/capabilities 回归；
schema/helper 双负控、schema 合法但 helper 拒绝（byte 超限/path 末段不符/逆序/
len/truncated/float/孤立 surrogate）、locally legal 但 oracle-only
替换（path/size/mtime/echo/snapshot/limit/truncated）及合法边界正控（含同 path
不同 metadata 与三行完全相同 JSON 行、K4/K5 截断与 dot/slash 邻接路径）。实际 LF
generation id 测试在 Linux/macOS 非 NTFS 复制重命名 generation 目录/manifest/
SQLite meta 一致改为 `old+"\nretained"`（CURRENT 不动），一次编码 `%0A` 精确
pin 200、空格包裹/纯空白 pin 409、空 pin 400、双重编码 literal `%0A` 409；Windows
跳过该文件系统敏感用例。库校验错误映射 typed 400；通用 worker/internal 500
走既有 sanitized envelope（不伪造不可达真实 500）。范围仅既有接口契约
docs/schema/Python tests，无生产行为变化。复现：
`XREF_BIN=target/release/xref python3 tools/test_api_v1_schema.py
FileBasenameContractHttpSchemaTest -v`。

**显式 mount 机器可验契约（#300）**：未 scope 成功响应仍由
`docs/api/schemas/file-basename-response.schema.json`（闭集 5 字段）验证；显式
`mount` 成功响应由新 `docs/api/schemas/file-basename-mount-response.schema.json`
（闭集 7 字段 `snapshot_id,mount,basename,limit,files,truncated,work`，`work`
闭集 8 字段直接透传 #278）验证；`docs/api/openapi-v1.yaml` 的
`GET /api/v1/files/basename` 200 为上述两 schema 的 `oneOf`，参数新增可选
`mount`（`type:string,minLength:1`），404 `not_found` 与 409
`snapshot_mismatch/mount_search_catalog_unavailable/mount_search_catalog_unsupported`
沿 #273 固定安全 envelope；不新增 capability feature/limit key（仍 37 endpoints/
35 features/76 limits）。`tools/test_api_v1_schema.py` 的
`check_file_basename_mount_data_semantics` 独立验证 mount 路径/UTF-8 字节/
字面回显/owner、闭集 7/8 字段、`candidate_entries_accessed` 恰 K+1/len 关系、
独立 binary-search `selector_validation_probes` oracle 与可选 catalog/selection
所有权；无 oracle 时不认证 SQLite/Git provenance。`FileBasenameMountSchemaContractTest`
与 `FileBasenameMountHttpSchemaTest` 及 Rust `file_basename_mount.rs` 的覆盖见
上文测试段；不宣称 Android17 #280 性能结论。

## 8.3 `GET /api/v1/files/basename-prefix`（#90 basename 前缀 Top-K）

独立只读路由，复用已验收的 #89 `Searcher::file_basename_prefix_top_k`；不改
现有 `/api/v1/files/basename`（#87 精确文件名）、`/api/v1/files/prefix`（#74
完整路径前缀）与 `/api/v1/files`（substring/offset）的参数、排序、字段或
兼容性。HTTP 路由本身不做 Web、模糊、续页、总数或跨快照查询；#97 的 Web
输入建议是独立前端适配，仅复用本路由（显式 `limit=8`）。

**请求**：必填 `snapshot_id`（必须等于当前已加载快照）与 `prefix`（字面
basename 前缀，匹配末级文件名，不匹配父目录前缀），可选 `limit`（默认 20，
上限 100）。

- **严格 query 白名单与一次编码**：只接受 `snapshot_id`、`prefix`、`limit`；
  key 与 value 都严格 percent-decode + 有效 UTF-8 校验一次，只判定不写回，
  不二次解码。未知/预算参数（含编码 key，如 `offset`、`cursor`、`path`、
  `basename`）、重复 decoded key（含编码变体）、畸形 `%` 与非法 UTF-8 一律
  typed `400 bad_request`。`prefix` 经一次 form/URL 解码后按字节字面匹配：
  中文、空格、前缀首尾空格、`+`（form 解码为空格，字面 `+` 用 `%2B`）、
  字面 `%`/`_`/`*` 均不二次解释（`%`/`_`/`*` 是普通字符，不 trim、不转大小写、
  不做 Unicode 归一化；NFC/NFD 保持不同）。例如 `prefix=100%25_` 解码一次为
  `100%_`；`prefix=double%2525` 解码一次为 `double%25`。
- **pin 与非法输入**：缺或空 `snapshot_id` 为 `400 bad_request`；与已加载
  快照不一致（含旧 pin）为 `409 snapshot_mismatch`，绝不打开/切换 index、不
  回落 CURRENT 或工作树。`prefix` 缺失/空串、含 `/` 或 `\`、含 NUL、超过 4096
  字节沿用 #89/#86 库层判据并映射为 typed `400 bad_request`（4096 字节合法）。
  `limit` 与 #87/#84 同口径：十进制 `1..=100`，缺省 20；`0`/`101`/空/非数字/
  `+1`（含 `%2B1`）/小数/负数/溢出/重复均 typed `400 bad_request`，不 clamp。
- **错误分流**：库返回的 `BasenamePrefixQueryError::InvalidLimit` /
  `InvalidPrefix` → typed `400 bad_request`；`SnapshotMismatch` →
  `409 snapshot_mismatch`（并与请求 pin 的 `check_snapshot` 一致，不回落）；
  `MissingMetadata { file_id }` 等内层快照不变量错误 → `500 internal`
  （`retryable=false`），**绝不当成无匹配或 400**；正常一致快照不会触发该
  不变量错误。HEAD 显式 `405 Method Not Allowed` + `Allow: GET`，空 body、
  不执行 query 提取或查询、零副作用；随后 GET 结果不变。
- **返回（200）**：仅以下 5 个顶层字段：`snapshot_id`（实际已加载 pin）、
  `prefix`（回显字面前缀）、`limit`（生效 limit）、`files[{path,lang,size,mtime}]`
  （先 basename UTF-8 字节升序，再完整规范化路径字节升序；为 #89 库输出顺序，
  adapter 不重排/过滤/扫表）、`truncated`（K+1 行 lookahead 语义；恰好 K 不
  截断）。不返回 total、cursor、complete、`work` 诊断计数或
  `BasenameEntry.file_id`。
- **Capabilities**：`endpoints` 包含 `/api/v1/files/basename-prefix`；
  `features.file_basename_prefix_top_k=true`；
  `limits.basename_prefix_limit_default=20`、`basename_prefix_limit_max=100`；
  既有 `features.file_basename_top_k` 与 `basename_limit_default=20`/
  `basename_limit_max=100` 保持不变。
- **测试**：
  - `crates/xref-server/tests/file_basename_prefix.rs`
    `files_basename_prefix_http_matches_library_oracle_and_strict_query_contract`：
    真实临时快照（单字前缀 `d`、同名异目录 `dup.c` 多条、Case/case 与
    File/file、NFC/NFD、中文、`space ` 尾空格与首空格负例、字面 `%`/`_`/`*`、
    `+`/`%2B`、`double%25` 一次解码、父目录 `srcdir/child.c` 负例、7/8 与
    25/默认 K 边界）与 #89 库逐项对拍完整 JSON/字段/顺序/work 界限；验证
    pin 400/409、非法前缀/limit、未知/重复/畸形编码、HEAD 405+Allow GET、
    capability、CURRENT/generations 不变，以及 `/files/basename`、
    `/files/prefix`、`/files` 三条旧路由回归。
  - `crates/xref-server/src/lib.rs` 单测
    `basename_prefix_error_mapping_splits_400_409_and_500`：直接验证错误分流
    helper：`InvalidLimit`/`InvalidPrefix` → 400 `bad_request`、
    `SnapshotMismatch` → 409 `snapshot_mismatch`、`MissingMetadata` → 500
    `internal`（JSON `retryable=false`、无 `files`），防止不变量错误被当 400/空。
  - `crates/xref-cli/tests/file_basename_prefix_serve.rs` 2 项真实 Git + 实际
    TCP `xref serve` + Searcher oracle：A/B 两固定代（B 含 rename/删除/新增
    同名、dirty 工作树、CURRENT 到 B）上 A/B 各自结果逐项对拍同代 #89 库；
    覆盖单字 `d`、重复 basename、0/K/K+1、大小写、NFC/NFD、中文、前缀首尾
    空格、`+`/字面 `%_*`、URL 一次解码（`100%25_`/`double%2525`/`a%2Bb`）、
    错 pin 409、非法输入、HEAD 405、capabilities 与三条旧路由回归。复现：
    `cargo test -p xref-server --test file_basename_prefix -- --nocapture`、
    `cargo test -p xref-server --lib basename_prefix_error_mapping -- --nocapture`、
    `cargo test -p xref-cli --test file_basename_prefix_serve -- --nocapture`。

**Web 显式「Filename prefix」模式（#91，`web/src/main.ts` / `index.html`）**：
`#search-mode` 新增独立 option `value="basename-prefix"`（标签 `Filename prefix`，
与 #88 `Exact filename` 的 `basename` 分开）；HTML 初始 `disabled hidden`，
只有 `capabilities.features.file_basename_prefix_top_k === true` 才启用显示
（与 `file_basename_top_k` 是独立 capability 位）。未启用时直接访问
`?q=...&mode=basename-prefix` 显示 `.basename-prefix-unavailable`（同时含
`.basename-unavailable`，role alert，说明缺少
`features.file_basename_prefix_top_k` 且无回退），**不发任何**
basename-prefix/basename/files/search 请求，不回落其它模式。显式提交时只发
`snapshot_id` 与 `prefix` 两个 query 参数（**不带 `limit`**，使用服务端默认
K=20；无 basename/path/offset/cursor/预算），`prefix` 由 `encodeURIComponent`
一次编码（字面 `+` 为 `%2B`、空格为 `%20`，`*` 按标准保持原样由服务端一次
解码按普通字符处理），不 trim、不转大小写、不做 Unicode 归一化、不解释
`%`/`_`/`*`。显式提交（Enter/模式选择）仍仅发这 2 参数请求（无每键提交/
自动补全）；#97 的输入建议是独立请求路径（显式 `limit=8`、250ms debounce，
不改变本显式提交请求形状）。搜索历史按 #88 返工后的规则记录**请求前捕获的
`requestPin`**：
`?q=<原文>&mode=basename-prefix&snapshot_id=<requestPin>`（不擦掉已有 pin；
Full/File/defs/symbol 等其它模式仍不带 pin）；复制链接在别代服务器重开、或
reload/Back 到旧 pin 历史时按既有 pinned rule 显示 pinned snapshot unavailable，
零 basename-prefix 请求、不返回当前代行、不回落 CURRENT；同代 Back 恢复原字面
输入与列表。结果按 API 顺序渲染完整路径（`.basename-prefix-hit`，无本地排序、
无 `file_id`/work）；`truncated=true` 显示 `.basename-prefix-truncated` 且无
Load more/分页；空结果 `.basename-prefix-empty`；400 显示
`.basename-prefix-error`（`data-http-status=400`/`data-error-code=bad_request`，
文本 `Invalid filename prefix (400 bad_request): ...`）；409/200 错 pin 显示
明确 `snapshot_mismatch` 与“不 fallback”提示并沿用全局 Reload；500 internal
显示服务端错误且不伪造结果。打开结果使用该响应的固定 `snapshot_id`；沿用
`searchRequestSeq` + 捕获 query/mode/pin/epoch，跨 query/mode（含
basename ↔ basename-prefix ↔ full ↔ file）/pin/file 的晚到响应全部丢弃。
既有 #88 Exact filename、Full、File path 及 offset 分页保持兼容；三种部署
base（`/`、`/openxref/`、`/openxref/xnu/`）通过 `npm run test:build-base`
构建检查，hermetic 测试另覆盖 `/openxref/nested/project/` 嵌套 base。

测试：`web/tests/xref-nav.spec.ts` 新增 8 项 hermetic（严格 2 参数/一次编码/
无 trim/字面 `+%_*`/截断无 Load more/空/400/capability 独立门禁直接链接零
请求；pinned 提交 URL/历史/Back/重开；响应 pin 打开+Arrow/Tab/Enter+Back；
409/200 错 pin/500 无回落；延迟旧 prefix 响应跨 query/exact/file/file-open；
反向延迟旧 exact/file/full 响应切到 prefix 全部丢弃；嵌套 base）；
`web/tests/file-basename-prefix-real.e2e.ts` 新增 6 项真实 Git +
实际 TCP `xref serve` + Chromium（A/B 两固定代 rename/删除/新增 dup、dirty
工作树、同代 #90 HTTP 正控逐项对拍、常见首字符 `d`、重名、`k20` 恰 K 20/
`k21` K+1 20+截断、大小写、中文、NFC/NFD、前缀首尾空格、字面 `+%_*`、
直接链接/键盘/同代 Back、旧 pin 链接在 B 零请求拒绝、capability 关闭零请求、
延迟旧响应跨 prefix/exact/file/file-open、同端口换 B 真实 409 不回落）。
复现：`cd web && npm run test:ui` 与
`cd web && XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts file-basename-prefix-real.e2e.ts`。

**Web「Filename prefix」输入建议（#97，纯前端，无后端改动）**：
仅复用 #90 `GET /api/v1/files/basename-prefix`；不改 #91 显式提交公式、无模糊
匹配/分页/其它搜索模式补全/通用组件。
- **触发门禁**：同时满足 `features.file_basename_prefix_top_k === true`、
  搜索框聚焦、已固定可用 `snapshot_id`（非空且无 pinned/snapshot error）、
  **视图固定 pin 与已加载 pin 一致**（无显式 pin 的正常浏览等效于已加载
  pin；history 恢复的不可用旧固定 pin 视图零建议请求且绝不用已加载 pin 顶替，
  Forward 回有效视图后恢复）、当前模式 `basename-prefix`、前缀有效（非空、
  不含 `/`/`\`/NUL、UTF-8 字节 ≤4096，沿用 #90 判据）才排程。非法前缀、
  未完成 IME、capability 关闭或无效 pin 零请求；deep link/Back 不自动触发
  建议。
- **请求与防抖**：约 250ms debounce；同一停顿最多一次请求（连打只保留最后
  一个 timer）；请求严格为 `snapshot_id` + `prefix` + `limit=8`（无
  basename/path/offset/cursor/预算）；`prefix` 原文不 trim、不转大小写、不做
  Unicode 归一化、不解释 `%_*` 通配符，一次 `encodeURIComponent` 编码。
- **IME**：`compositionstart` 取消待发 timer、清空建议并递增独立
  `basenamePrefixSuggestionSeq` 使在途响应失效；组词期间零请求；
  `compositionend` 与随后的 `input` 合并为一次以确认原文+当前固定 pin 的请求；
  keydown 短路同时读取前端维护的 `searchImeComposing`、事件 `isComposing` 与
  `keyCode=229`，组词状态下 Enter/方向键（即使合成事件 `isComposing=false`、
  `keyCode=13/40` 且尚无 compositionend）不提交、不移动结果焦点、不选择建议。
- **撤回与竞态**：输入、焦点离开（焦点移到建议内除外）、模式、快照/文件/
  搜索/导航/Back/失败状态变化均撤回旧建议；沿用独立 request seq + 捕获
  prefix/pin 检查丢弃慢响应；`snapshot_mismatch`（409 或响应错 pin）只在建议
  区显示 `.basename-prefix-suggestion-error`（`data-http-status`/
  `data-error-code`，说明不 fallback）且不自动重试/换 pin/回落 CURRENT；
  空结果隐藏建议列表。
- **无副作用**：建议请求/渲染不调用 `recordState`/`pushState`、不修改已提交
  results/URL/history、不递增 `searchRequestSeq`/`viewEpoch`/`detailEpoch`，
  不影响在途显式搜索；失败不替换已提交结果。
- **显示**：建议容器 `#basename-prefix-suggestions` / `.basename-prefix-suggestion`
  按服务端顺序渲染完整路径 `.tx`（区分重名，无本地重排，不渲染 work/
  file_id），旁边 `.ln` 仅显示 lang；不含额外响应字段。
- **键盘/点击**：普通 Enter（无 active suggestion）仍走 #91 显式提交；方向键
  仅在建议列表内移动 active（不提交、无 URL 副作用）；仅主动选中后 Enter 或
  点击建议才用**该建议响应中的固定 `snapshot_id`** 调用既有 `openFile`；
  Esc 关闭建议且不提交（保留输入/焦点，不触发显式搜索）；Tab 不被拦截，默认
  焦点移动并撤回建议。
- **测试**：`web/tests/xref-nav.spec.ts` 新增 11 项 hermetic（fake clock + 网络
  gate 覆盖连打只发一次、limit=8/字面一次编码/完整路径顺序/无副作用/Esc；
  capability 关闭零请求；空/`/`/`\`/NUL/>4096 字节非法前缀与 unavailable pin
  零请求 + 4096 边界；IME pending 取消/在途失效/组词键/keyCode229/确认后一次；
  history 恢复不可用旧固定 pin 后输入零请求且不出现 snapshot_id=B、Forward
  回有效视图恢复；`searchImeComposing` 活跃时 `isComposing=false`/keyCode13
  Enter 与 ArrowDown 不提交/不写 URL/不移动结果焦点、compositionend 后建议与
  显式提交恢复；方向键/Enter 选建议用响应 pin/普通 Enter 显式 #91/Tab/Esc/点击；
  空/409/响应错 pin/500 无 side effects/fallback/retry；慢响应与输入/模式/文件
  撤回；建议不使在途显式搜索失效；deep link/非建议 Enter/Back 无自动建议）；
  `web/tests/file-basename-prefix-suggestions-real.e2e.ts` 新增 2 项真实 Git +
  实际 TCP `xref serve` + Chromium（A/B 双固定代同代 #90 `limit=8` 完整路径与
  顺序对拍、重名、中文/空格/字面 `%`、键盘与点击使用响应 pin、普通 Enter 显式
  #91 无 limit、deep link；B 代 rename/new pin 隔离与 unavailable pin 零请求）。
  既有 #91 的 8 项 hermetic + 6 项 real e2e 保持通过；当前全套
  `npm run test:ui` **206 passed**（含 #98/#99/#100/#101 与共用固定模式历史提交门禁），
  `npm run test:build-base` 通过，新 real e2e 2 项与 #91 real e2e 6 项通过。
  复现：`cd web && npm run test:ui` 与
  `cd web && XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts file-basename-prefix-suggestions-real.e2e.ts`。

**机器可验契约（#231）**：既有 `GET /api/v1/files/basename-prefix` 的已实现行为
formalize 于 `docs/api/openapi-v1.yaml`（`operationId=getFilesBasenamePrefix`，
OpenAPI 路径集 26→27，仅补既有路径，不改默认 HTTP 语义/生产 Rust/CLI/MCP/Web/
索引/retained 构造器/其它 endpoint/新增字段）、Draft 2020-12
`docs/api/schemas/file-basename-prefix-response.schema.json`（闭集 5 顶层字段
`snapshot_id,prefix,limit,files,truncated` 与闭集 4 字段 files rows
`path,lang,size,mtime`，无 file_id/total/cursor/next_cursor/complete/work）及
`tools/test_api_v1_schema.py` 的独立 `check_file_basename_prefix_data_semantics`
与 `FileBasenamePrefixContractHttpSchemaTest`。本地可证明不变量：`snapshot_id`
非空且为加载器最小 safe generation component（镜像
`segments::is_safe_component`：非 `.`/`..`、无 `/`/`\`/`:`/NUL；不 trim、
不加 OS 路径限制，合法加载的 LF/CR/空白 generation id 仍允许；请求解析/错 pin
409 不变），schema pattern 编码该最小 safe component，helper 另对
`snapshot_id`、`prefix` 与 opaque 字符串做 UTF-8 可编码校验（仅 helper 拒绝
Rust `String`/SQLite UTF-8 无法表示的孤立 surrogate，合法 Unicode/控制符/NUL/
空 metadata 不禁止）；`prefix` 非空 UTF-8 字节前缀、无 NUL/`/`/`\`、<=4096
UTF-8 字节（schema maxLength 仅码点上界，helper 校验字节），仅匹配每条
path 最后一个 `/` 段（basename）的字面字节前缀，父目录或完整 path 前缀绝不
匹配；不 trim/不折叠大小写/不做 Unicode 归一化/不解释通配符，空格/中文/
emoji/NFC/NFD/字面 `%`/`_`/`*`/`+`/`%2B`/`%25`/`%2525` 均按字面字节（一次
form 解码 raw `+`→空格，`%2B` 才是字面 `+`，`%25` 字面 `%`，`%2525` 一次
解码为 `%25` 非双重解码）；`limit` 默认 20，strict ASCII 十进制 1..=100，
合法前导零含超长等值零串按数值解析回显，不 clamp；files 每行 `path` 为已装载
SQLite `files.path` 原文（opaque 文本，不臆造长度/CR/LF/NUL 限制），`lang` 为
SQLite `files.lang TEXT NOT NULL` opaque 文本（null 不可加载），`size` 是
`BasenameEntry.size: u64`（`Store::all_files` 将 SQLite INTEGER i64 强转 u64），
schema/helper 允许完整 u64 0..=2^64-1（与 tree 响应一致，不同于
`/api/v1/files` 的 signed i64 FileSearchRow），`mtime` 为 signed i64 全范围；
files 先按 basename（最末段）UTF-8 字节非降序，再按完整存储路径 UTF-8 字节
非降序（相等 key 按内部 file id 排序且不暴露），`files.path` 非 UNIQUE（仅
`path_key`/`doc_id` 唯一，`Store::all_files` 不按 path 去重），可加载 SQLite
metadata 可返回同 path 多行、同名异目录多行甚至完全相同的四字段 JSON 行，
schema 无 `uniqueItems`、helper 允许非降序相等 key 不误拒；每条 path 的最后
一个 `/` 段按字节 `starts_with` 回显 prefix，`len(files)<=limit`，
`truncated=true ⇒ len(files)==limit`（非空），`len(files)<limit ⇒
truncated=false`，恰 `len==limit` 时本地允许 true/false（真实 K+1/恰 K 需
oracle）；K+1 是匹配 rows 的 lookahead（跨桶与桶内均成立），不是 basename
bucket 数；context 可校验请求 raw pin/prefix/effective K 与回显逐字节一致，
空 requested pin/非法 requested prefix 拒绝，非空带空白/换行 pin 不 trim。
无 oracle 时不认证 SQLite `files` 行 provenance/availability、Git blob size、
捕获 metadata、隐藏 id tie 顺序或 K+1 真值；`expected_files`/
`expected_truncated` 由独立 raw SQLite `files` rows oracle（Python UTF-8 byte
basename-prefix 过滤、独立 `(basename-bytes, path-bytes, internal-id)` 排序与
K+1 row lookahead）与 raw Git `ls-tree -r -l -z`/原始 blob 对拍，真实 clean Git
A/B/C 语料（100→101 个 `mp_*` bucket，目录名反向 `dir_099..dir_000` 使
basename 排序与完整 path 排序相反；前 10 桶同名异目录双行，A 110 行/B 111 行/
C 删桶 000 加桶 101 110 行；`dup/a/deep/shared.c` 同名异目录；`z_dir/a.c` 与
`a_dir/a_b.c` 排序反向；大小写、NFC/NFD、中文/emoji、空格/首空格/双空格、字面
`+`/`%`/`_`、父目录前缀负例；rename 与内容变更、捕获 mtime/size；dirty 工作树/
CURRENT tombstone 不漂移）与单独**明确标注为合成注入、非真实 Git 源**的
SQLite `files` metadata（重复 path 与三行完全相同四字段投影、u64 max/
i64 min/max、SQLite -1→u64 max、opaque NUL/CRLF 路径与 lang、Unicode D7FF→E000
surrogate-gap、FFFF→U+10000 carry、U+10FFFF open upper、ASCII 0x7F→U+0080
carry、4096/4097 字节 ASCII/多字节边界、字面 `*`/`%`/`+`/`%2B`、尾随 LF basename）
明确区分（正常 builder path 唯一，合成 metadata 才重复）。真实 HTTP 覆盖
K1/20/99/100 与跨桶/桶内 K+1、exact-K/K+1/nohit、default limit、固定 pin、
CURRENT/dirty、严格 query/一次解码/encoded key/错 pin 优先级、缺/空 pin、
long leading zeros、4096/4097 UTF-8 byte、一次编码 `%2B`、HEAD 405+Allow GET
空 body、其它方法 405、旧 `/api/v1/files`/`files/basename`/`files/prefix`/
capabilities 回归；schema/helper 双负控、schema 合法但 helper 拒绝（byte 超限/
末段不符/桶间或同 basename path 逆序/len/truncated/float/孤立 surrogate）、
locally legal 但 oracle-only 替换（path/lang/size/mtime/echo/snapshot/limit/
truncated）及保留 #229 的 4 项 oracle-only 等路径 tie 顺序交换/重复替换负控
（schema 与无 oracle helper 接受局部合法形状，独立 SQLite expected rows 对照
4/4 拒绝）；实际 LF generation id 测试在 Linux/macOS 非 NTFS 复制重命名
generation 目录/manifest/SQLite meta 一致改为 `old+"\nretained"`（CURRENT
不动），一次编码 `%0A` 精确 pin 200、空格包裹/纯空白 pin 409、空 pin 400、
双重编码 literal `%0A` 409，Windows 跳过该文件系统敏感用例。库校验错误映射
typed 400；通用 worker/internal 500 走既有 sanitized envelope（不伪造不可达
真实 500，由既有 Rust 单位测试覆盖 mapping）。范围仅既有接口契约 docs/schema/
Python tests，无生产行为变化。复现：
`XREF_BIN=target/release/xref python3 tools/test_api_v1_schema.py
FileBasenamePrefixContractHttpSchemaTest -v`。

## 8.4 `GET /api/v1/symbols/name-prefix`（#103 固定快照符号名前缀 Top-K）

独立只读路由，薄转发到已验收的 #102
`Searcher::symbol_name_prefix_top_k(snapshot_id, prefix, Some(limit))`；不改旧
`/api/v1/symbols`（子串/offset，见 §7）、`/api/v1/refs` 或
`/api/v1/relationships` 的参数、排序、字段或兼容性，不做 Web/MCP/CLI、位置
选择、qualified name、跨项目、模糊/substring、游标/总数/分页或索引格式变更。
路由不重排、不重扫、不过滤（不加可导航过滤），只序列化库查询结果。

**请求**：必填 `snapshot_id`（必须等于当前已加载快照）与非空字面 `prefix`；
可选严格十进制 `limit`（默认 20，范围 `1..=100`）。

- **严格三参数白名单与一次编码**：只接受 `snapshot_id`、`prefix`、`limit`；
  key 与 value 都严格 percent-decode + 有效 UTF-8 校验一次，只判定不写回，
  不二次解码。未知参数（含 `offset`/`cursor`/`name`/`role`/`path` 及编码 key）、
  重复 decoded key（含编码变体）、畸形 `%`、非法/截断 UTF-8 一律 typed
  `400 bad_request`。`prefix` 经一次 form/URL 解码后按 UTF-8 字节字面匹配：
  不 trim、不转大小写、不做 Unicode 归一化（NFC/NFD 保持不同），不把
  `%`/`_`/`*` 当通配符；`+` form 解码为空格，字面 `+` 用 `%2B`、字面 `%`
  用 `%25`（与 #90 同口径）；`snapshot_id`/`prefix` 的值只用于判定/转发，
  不写回原始 query。
- **pin 与非法输入**：缺或空 `snapshot_id` 为 `400 bad_request`；与已加载
  快照不一致（含旧 pin）为 `409 snapshot_mismatch`，由 `check_snapshot` 在
  输入校验之前判定，绝不读取/切换 CURRENT、不回落或打开工作树。`prefix`
  缺失/空串、含 NUL、超过 4096 UTF-8 字节沿用 #102 库判据并映射为 typed
  `400 bad_request`（4096 字节边界合法）；`limit` 十进制 `1..=100`，缺省
  20，`0`/`101`/空/非数字/`+1`（含 `%2B1`）/小数/负数/溢出/重复均 typed
  `400 bad_request`，不 clamp。库返回的 `InvalidPrefix`/`InvalidLimit` 为
  400；库 `SnapshotMismatch` 为 409 `snapshot_mismatch`；`Storage` 等库内/
  存储错误映射为通用 `500 internal`（`retryable=false`），响应不包含 SQL、
  路径或内部错误原文。
- **HEAD**：显式 `405 Method Not Allowed` + `Allow: GET`，空 body，不执行
  query 提取或数据库查询、零副作用；随后 GET 结果不变。
- **返回（200）**：仅以下 5 个顶层字段：`snapshot_id`（实际已加载 pin）、
  `prefix`（回显字面 UTF-8 前缀）、`limit`（生效 K）、`entries[]`、
  `truncated`（K+1 行 lookahead；恰好 K 不截断）。每项只含 #102 现有身份
  字段 `symbol_id,name,scheme,kind,lang,container`（`container` 为 SQL NULL
  时 JSON `null`），按 `name` UTF-8 字节升序再 `symbols.id` 升序，同名不同
  身份（不同 id/scheme/kind/lang/container）不合并；不 join `symbol_locations`、
  不伪造/返回位置、不按可导航性过滤（无位置的外部/orphan 身份仍可作为候选
  返回）。不返回 `total`/`cursor`/`next_cursor`/`work`/`SymbolPrefixTopKWork`
  或位置字段；条目 `symbol_id` 只在响应 `snapshot_id` 下可解释。
- **Capabilities**：`endpoints` 包含 `/api/v1/symbols/name-prefix`；
  `features.symbol_name_prefix_top_k=true`；
  `limits.symbol_name_prefix_limit_default=20`、
  `symbol_name_prefix_limit_max=100`；既有 `features.symbol_search`、
  `limits.symbols_limit_max=500` 等字段保持不变。
- **测试**：
  - `crates/xref-server/tests/symbol_name_prefix.rs`
    `symbols_name_prefix_http_matches_library_oracle_and_strict_query_contract`：
    真实临时索引（由 `Store::open_rw` 注入任意符号身份并保留 C 源符号）与
    #102 库逐项对拍完整 JSON/字段/顺序，覆盖 25 个同名异 scheme/kind/lang/
    container 身份（default 20/K=1/24/25/100、不合并）、7/8 K/K+1、大小写、
    Unicode NFC/NFD/中文/空格、字面 `%`/`_`/`*`/`+` 与 `%2B`/`%25`/`%2525`
    一次编码、无位置 orphan、无命中、4096 字节边界合法、非法前缀/limit、
    缺/空/错 pin（错 pin 先于输入校验，409）、HEAD 405+`Allow: GET`、
    CURRENT/generations 不变、旧 `symbols`/`refs`/`relationships` 路由回归与
    capabilities。复现：`cargo test -p xref-server --test symbol_name_prefix -- --nocapture`。
  - `crates/xref-server/src/lib.rs` 单测
    `symbol_name_prefix_error_mapping_splits_400_409_and_sanitized_500`：直接
    验证错误分流 helper：`InvalidLimit`/`InvalidPrefix`→400、`SnapshotMismatch`
    →409、`Storage`→500 `internal` 且 JSON/消息不泄露注入的 SQL/路径/密钥
    原文、`retryable=false`、无 `entries`/`work`。复现：
    `cargo test -p xref-server --lib symbol_name_prefix_error_mapping -- --nocapture`。
  - `crates/xref-cli/tests/symbol_name_prefix_serve.rs` 2 项真实 Git + 实际
    TCP `xref serve` + 同代 #102 库 oracle：`cli_serve_symbols_name_prefix_real_git_two_generations_oracle_and_errors`
    （A/B/C 固定代；A 含 `alpha_old/alpha_keep/alpha_remove/alpha_extra/Alpha_case`，
    B 改名 `alpha_new`/移除 `alpha_remove`/新增 `alpha_added` 并保留其余；A/B
    各自逐项对拍 K/K+1/default20/max100、同名不同身份、Unicode/空格/字面
    `+%_*`/无命中/orphan；B 发布、CURRENT 移动、脏工作树后 A 仍只读 A、B 只读
    B；A/B 互用错 pin 与 pin C 409；非法参数/重复/编码 400；HEAD 405；旧
    `symbols`/`refs`/`relationships` 路由回归；CURRENT 与 generation 目录集合
    不被请求改写）与 `cli_serve_symbols_name_prefix_head_405_and_capabilities`
    （HEAD 405+Allow GET 后 GET 不变；capabilities endpoint/feature/limits）。
    复现：`cargo test -p xref-cli --test symbol_name_prefix_serve -- --nocapture`。

**机器可验契约（#228）**：既有 `GET /api/v1/symbols/name-prefix` 的已实现行为
formalize 于 `docs/api/openapi-v1.yaml`（`operationId=getSymbolsNamePrefix`，
OpenAPI 路径集 24→25，仅补既有路径，不改默认 HTTP 语义/生产 Rust/CLI/MCP/Web/
索引/retained 构造器/其它 endpoint/新增字段）、Draft 2020-12
`docs/api/schemas/symbol-name-prefix-response.schema.json`（闭集 5 顶层字段
`snapshot_id,prefix,limit,entries,truncated` 与闭集 6 字段 entries
`symbol_id,name,scheme,kind,lang,container`，container SQL NULL→null，无 location/
total/cursor/work/filter 字段）及 `tools/test_api_v1_schema.py` 的独立
`check_symbol_name_prefix_data_semantics` 与 `SymbolNamePrefixContractHttpSchemaTest`。
本地可证明不变量：`snapshot_id` 非空且为加载器最小 safe generation component
（镜像 `segments::is_safe_component`：非 `.`/`..`、无 `/`/`\`/`:`/NUL；不 trim、
不加 OS 路径限制，合法加载的 LF/CR/空白 generation id 仍允许；请求解析/错 pin
409 不变，非空 raw pin 逐字节比较，空 pin 400；目标 pin 空白/包裹/旧代 409 仍
先于 prefix/limit 语义校验，而严格 query 提取畸形/重复/未知 400 先于 pin）；
schema pattern 编码该最小 safe component，helper 另对 `snapshot_id` 与所有 opaque
元数据字符串做 UTF-8 可编码校验（仅 helper 拒绝 Rust `String`/SQLite UTF-8 无法
表示的孤立 surrogate，合法 Unicode/控制符/NUL/空 metadata 不禁止）；`prefix`
非空 UTF-8、无 NUL、<=4096
UTF-8 字节（schema maxLength 仅码点上界，helper 校验字节），字面不 trim/不折叠
大小写/不做 Unicode 归一化/不解释通配符，`%`/`_`/`*`/`+`/`%2B` 字面，空格/
NBSP/NFC/NFD/中文按字节；`limit` 整数 1..=100（默认 20，严格 ASCII 十进制，
合法前导零含超长零串按数值解析回显数值，不 clamp）；entries 按 `name` UTF-8
字节升序再 `symbol_id` 升序严格排列，`symbol_id` 页内唯一（i64 存储域，不强制
正数/不跨代解释），同名异身份保留，每条 `name` 必须 byte-literal starts_with
回显 prefix；`len(entries)<=limit`；`truncated=true ⇒ len==limit` 且非空，
`len<limit ⇒ truncated=false`，恰 `len==limit` 时本地允许 true/false（真实
K+1/恰 K 判断需 oracle）；context 可校验请求 raw pin/prefix/effective K 与回显
逐字节一致、空 requested pin/非法 requested prefix 拒绝，非空带空白/换行 pin
不 trim。schema 另静态编码闭集/类型/i64/limit/entries maxItems 100/prefix
NUL-free 非空码点界/uniqueItems/truncated-true=>entries 非空。无 oracle 时
不认证 SQLite 行 provenance/availability 或 K+1 真值；`expected_entries`/
`expected_truncated` 等由独立 SQLite `symbols` identity rows oracle（Python
UTF-8 byte prefix 过滤、独立 `(name bytes, symbol_id)` 排序与 K+1 lookahead）
与 raw Git blob C 函数名独立抽取对拍，真实 A/B/C clean Git 语料（A 100 个真实
C 函数分 a=60/b=40 两桶；B 新增 `rp_bucket_a_999` 共 101 个，K=100 跨桶真截断
漏 `rp_bucket_b_039`；C 删除 `a_000` 加 `c_000` 共 101 个）与显式注入 SQLite
metadata（25 同一 `dup` 异 scheme/kind/lang/container 含 NULL、7/8 K/K+1、字面
`%`/`_`/`*`/`+`/`%2B`/`+`、NFC/NFD/中文/大小写/前后/仅有空格/NBSP、4096 字节
ASCII/CJK、无 location 的 ext_orphan、两代相同裸 id 不同身份）明确区分“合成
metadata 非 Git 源”。真实 HTTP 覆盖 K1/20/99/100、K/K+1、跨桶排序、无命中、
固定 A/B、C/dirty/CURRENT move/no-write、两个真实 pin、严格 query/一次编码
（raw `+`→空格、`%2B` 字面 +、`%2525`→`%25` 非双重解码、encoded key/value）、
错 pin 优先级、0/101/长前导零、4096 合法/4097 非法 UTF8 字节、NUL、HEAD 405+
`Allow: GET` 空 body、其它方法 405、HEAD 后 GET 不变、旧 `/api/v1/symbols`/
capabilities 回归；schema/helper 双负控、schema 合法但 helper 拒绝（byte 超限/
wrong prefix entry/序/重复 id/len/truncated/float）、locally legal 但 oracle-only
替换（truncated 翻转、entry metadata/id/name/prefix/snapshot/limit 替换）、真实
回包变异负控（六个加载器不可产生 snapshot 形状 `x/y`/`x\y`/`x:y`/NUL/`.`/`..`；
`snapshot_id` 与各 opaque 元数据字段孤立 surrogate 的 helper-only 负控），以及合法
正控（exact-K 非截断/真实 K+1 截断、空 no-hit、i64 边界含同名真 i64 MIN/-2/MAX、
U+10FFFF 与 `q+U+10FFFF` carry、U+D7FF→U+E000 surrogate-gap 邻接、名称合法 NUL
suffix、空/None/opaque/控制符元数据、纯空白/含 LF/CR 非空 snapshot id）。实际 LF
generation id 测试在 Linux/macOS/
非 NTFS 文件系统真实复制重命名 generation 目录/manifest/SQLite meta 一致改为
`old+"\nretained"`（CURRENT 不动），一次编码 `%0A` 精确 pin 200、空格包裹/纯空白
非空 pin 409、空 pin 400、双重编码 literal `%0A` 409；Windows 跳过该文件系统
敏感用例（schema/helper 仍本地验证 LF/空白 snapshot id 合法）。500 不伪造触发
（OpenAPI 记录通用 sanitized `internal`，既有 Rust mapping 单测覆盖）。范围仅
既有接口契约 docs/schema/Python tests，无生产行为变化。复现：
`XREF_BIN=target/release/xref python3 tools/test_api_v1_schema.py
SymbolNamePrefixContractHttpSchemaTest -v`。

## 8.5 `GET /api/v1/symbols/location`（#105 固定快照单身份位置查询）

独立只读路由，薄转发到 #104
`Searcher::symbol_location_by_id(snapshot_id, symbol_id)`；不改 #103 候选
响应、旧 `/api/v1/symbols`、`/api/v1/refs`、`/api/v1/relationships`、库选址
顺序或持久索引，不做 Web/MCP/CLI、批量位置、全候选展开、跨索引、排序、
重扫目标之外符号、读取工作树或 HTTP 层坐标计算/UTF-16 转换；不暴露内部
`SymbolLocationWork`（VM steps/访问行数等诊断不进入响应）。#270 从本路由
提取同一薄查询/render helper 供 `POST /api/v1/context` 单个
`kind=symbol_location` item 复用，GET 参数/响应/错误/HEAD/capabilities 契约
逐字段不变。

**请求**：必填 `snapshot_id`（必须等于已加载快照）与**单个十进制正整数**
`symbol_id`；无其他参数。

- **严格两参数白名单与一次解码**：只接受 `snapshot_id`、`symbol_id`；key 与
  value 都严格 percent-decode + 有效 UTF-8 校验一次，只判定不写回，不二次
  解码。未知参数（`limit`/`prefix`/`role`/`origin`/`path`/`cursor`/`work` 及编码
  key）、重复 decoded key（含编码变体）、畸形 `%`、非法/截断 UTF-8 均 typed
  `400 bad_request`。编码 key/value 仅解码一次后使用（如 `%73ymbol_id`、
  `%31` 数字）；验证器不修改 extractor 的解码结果。
- **`symbol_id` 格式**：仅 ASCII 十进制数字；`0`、负数、`+1`/`%2B1`、小数、
  十六进制、科学计数、前导/尾随空格（含 `%20`/raw `+` 解码空格）、NUL、
  非数字、int64 溢出均 typed `400 bad_request`，不 clamp。
- **pin 与校验顺序**：缺/空 `snapshot_id` 为 `400 bad_request`；与已加载
  快照不一致（含旧 pin）为 `409 snapshot_mismatch`，由 `check_snapshot` 在
  `symbol_id` 解析前判定（错 pin 同时带非法/缺失 `symbol_id` 仍 409），绝不
  切换 CURRENT、读取工作树、按同名/别名或另一快照兜底。
- **三态（互不混淆）**：
  - **已定位 → `200` + `status:"located"`**：顶层字段精确为 `snapshot_id`、
    `symbol_id`、`name`、`scheme`、`kind`、`lang`、`container`、`status` 与
    `location`。`location` 精确为 `{location_id, path, role, start_byte,
    end_byte, line, col, end_line, end_col}`：`path` 为已装载快照校验过的
    repo-relative 路径；`role` 为 #104 原始存储 role（`definition`/
    `declaration`/其它，绝不改写）；`start_byte`/`end_byte` 是 **0-based
    UTF-8 字节半开区间**；`line`/`col`/`end_line`/`end_col` 是原样存储的
    **1-based 行号 / 1-based 字节列**展示缓存（不伪装成 0-based、不换算
    UTF-16）。
  - **已知身份但无可读位置（orphan/external/无行/全坏行）→ `200` +
    `status:"no_readable_location"`**：仍返回同一组身份字段，但**不带
    `location` 字段**（也不返回 `null` location/work）。
  - **未知 `symbol_id` → `404 not_found`**（共享错误 envelope，稳定错误码
    `not_found`；错误正文含 symbol/snapshot 提示、无本机路径），与无位置
    `200` 严格区分。
- **其它错误分流**：
  - 候选位置硬上限（#104 `LocationLimitExceeded`，>4096 行候选且未选出有效
    定义）→ **`500 symbol_location_limit_exceeded`**（`retryable=false`，通用
    安全文案，不含库错误原文/本机路径；**绝不伪装成 `no_readable_location`**
    或 404/409），错误码已加入 `docs/api/schemas/error.schema.json`。
  - 库内 `Storage`/内部失败 → 通用 `500 internal`（`retryable=false`，不透传
    SQL、本地路径或库错误原文）。
  - 库 `SnapshotMismatch` → `409 snapshot_mismatch`（并已在入口经
    `check_snapshot` 先判定）。
- **HEAD**：显式 `405 Method Not Allowed` + `Allow: GET`，空 body，无参数
  handler，不解析 query、不执行定位、零副作用；随后 GET 结果不变。
- **Capabilities**：`endpoints` 包含 `/api/v1/symbols/location`；
  `features.symbol_location_by_id=true`；既有 `symbol_name_prefix_top_k`、
  `symbol_search`、`limits.symbols_limit_max` 等保持不变。
- **测试**：
  - `crates/xref-server/tests/symbol_location.rs` **2 passed**：
    `symbols_location_http_matches_library_oracle_and_strict_query_contract`
    （同名异身份两路径、api_fn 真实声明/定义、declaration-only role、CRLF+é
    line2 byte-col10、orphan/empty 的 200 no_readable_location 无 location、
    未知 id 404 not_found、缺/空 snapshot 400、错 pin 409 优先、所有非法
    symbol_id 与重复/未知/畸形编码 400、编码 key/value 一次解码正面、HEAD
    405+Allow GET+GET 不变、旧 symbols/name-prefix/refs/relationships 回归、
    #103 候选 ID 直接进入 #105 与 #104 库逐项对拍、capabilities、CURRENT/
    generations 不变）与
    `symbols_location_hard_limit_is_distinct_error_not_no_readable_location`
    （4097 行候选 → HTTP 500 `symbol_location_limit_exceeded` 非 200
    no-readable/非 404/409，retryable=false，无 status/location/work/路径/SQL）。
  - `crates/xref-server/src/lib.rs` 单测
    `symbol_location_error_mapping_splits_404_409_limit_and_sanitized_500`
    **1 passed**（UnknownSymbol→404 not_found；SnapshotMismatch→409；
    LocationLimitExceeded→500 `symbol_location_limit_exceeded` 独立码且无
    status/location/work；Storage 注入 SQL/路径/密钥→500 `internal` 脱敏且
    JSON/消息不泄露原文）。
  - `crates/xref-cli/tests/symbol_location_serve.rs` **1 passed**：
    `cli_serve_symbols_location_real_git_two_generations_oracle_and_errors`
    — 真实 Git A/B/C + 实际 TCP `xref serve` + #104 库 oracle：#103
    `/symbols/name-prefix` 候选 ID 直接请求 `/symbols/location` 并逐项对拍
    （同名 `shared_name` 两路径/两 ID、`api_fn` definition/declaration、
    `ctrl_decl` raw declaration、CRLF+é line2 col10、orphan/empty
    no_readable_location 无 location、未知 id 404、硬上限 4097 行→500
    `symbol_location_limit_exceeded`）；B rename/remove/add、A/B 各自结果、
    dirty 工作树隔离、A/B 互用错 pin 与 pin C 409、实际 TCP 重复/非法/编码
    参数 400、HEAD 405+Allow GET 后 GET 不变、capabilities、旧
    symbols/name-prefix/refs/relationships 回归、CURRENT 与 generation 目录
    集合不被请求改写。复现：
    `cargo test -p xref-server --test symbol_location -- --nocapture`、
    `cargo test -p xref-server --lib symbol_location_error_mapping -- --nocapture`、
    `cargo test -p xref-cli --test symbol_location_serve -- --nocapture`。

**机器可验契约（#233）**：既有 `GET /api/v1/symbols/location` 的已实现行为
formalize 于 `docs/api/openapi-v1.yaml`（`operationId=getSymbolsLocation`，
OpenAPI 路径集 27→28，仅补既有路径，不改默认 HTTP 语义/生产 Rust/CLI/MCP/Web/
索引/retained 构造器/其它 endpoint/新增字段）、Draft 2020-12
`docs/api/schemas/symbol-location-response.schema.json`（`oneOf` 两个闭集
200 形状：`status="located"` 恰 9 顶层字段 `snapshot_id,symbol_id,name,scheme,
kind,lang,container,status,location`，`location` 恰 9 字段 `location_id,path,
role,start_byte,end_byte,line,col,end_line,end_col`；`status=
"no_readable_location"` 恰 8 个身份+status 字段且完全不带 `location`（非
null）；无 `work`/`total`/`cursor`/`next_cursor`/`symbol`）及
`tools/test_api_v1_schema.py` 的独立 `check_symbol_location_data_semantics`
与 `SymbolLocationContractHttpSchemaTest`。本地可证明不变量：`snapshot_id`
非空且为加载器最小 safe generation component（镜像
`segments::is_safe_component`：非 `.`/`..`、无 `/`/`\`/`:`/NUL；不 trim、
不加 OS 路径限制，合法加载的 LF/CR/空白 generation id 仍允许；请求解析/错 pin
409 不变；schema pattern 编码该最小 safe component）；`symbol_id` 为
1..=i64MAX 正整数；`name`/`scheme`/`kind`/`lang` 为 opaque SQLite 文本、
`container` 为 opaque 字符串或 null，helper 仅做 UTF-8 可编码校验并拒绝 Rust
`String`/SQLite UTF-8 无法表示的孤立 surrogate（合法 Unicode/控制符/NUL/空
metadata 不禁止）；located `location_id` 为 signed i64 全域（正常 builder
自增为正，但可加载注入 SQLite i64 metadata 不臆造 positive CHECK）；
`path` 镜像 #104 校验的安全 repo-relative path：非空 UTF-8 <=4096 bytes（schema
maxLength 仅码点上界，helper 校验字节）、无 NUL/控制字符（Rust
`char::is_control`=Cc）、不以 `/` 开头、无 `\`/`:`、各 `/` 段非空且不为
`.`/`..`（空格/中文/emoji/字面 `+`/`%` 均为普通字符）；`role` 为原始非空存储
role 且不含 NUL/控制字符（`definition`/`declaration`/其它任意非空 raw role
原样保留不改写）；`start_byte`/`end_byte` 为 0-based UTF-8 字节半开区间
`[start_byte,end_byte)` 的 Rust u32 0..=4294967295 且 helper 要求
`start_byte < end_byte`；`line`/`col`/`end_line`/`end_col` 为原始存储的
1-based 行号/1-based 字节列展示缓存，Rust u32 1..=4294967295，helper 要求
`end_line >= line` 且同行 `end_col > col`，并按 #104 的 byte-offset/
`line_col_at` 生产者（仅 `\n` 换行、1-based 字节列、u32 溢出饱和到
`u32::MAX`）施加本地可证明的算术可行性：两端均满足
`offset >= (line-1)+(col-1)`，若 `line==1` 则 `col == min(offset+1,
u32::MAX)`；同行 `end_col == min(col + (end_byte-start_byte), u32::MAX)`
（保留严格增大，饱和端点按 min 计算，不误拒饱和）；跨行
`end_byte-start_byte >= (end_line-line) + end_col - 1`；使用 Python 宽整数
避免溢出，仅判断可行性，仍由真实 raw content/oracle 验证实际行位置与
UTF8 边界（schema 仅编码 u32 边界与形状，不表达动态算术）；`path`/`role`
的 C0/C1 控制字符模式由 schema pattern 与 helper 一致拒绝。helper context 校验 raw non-empty `snapshot_id` 与 raw
`symbol_id`（ASCII 十进制数字、正 i64、合法前导零含超长零串按数值解析；
0/负/`+1`/小数/hex/科学计数/空白/NUL/非 ASCII/溢出/孤立 surrogate 拒绝）与
回显一致、expected status/identity/location 上下文；本地 helper **不**认证
符号存在/身份来源、location 候选的文件归属（file id/path/hash/size/pack
与加载快照 FileMeta 一致）、真实快照/raw Git content bytes、UTF-8 边界端点、
展示缓存 line/col 与 content bytes 一致（仅 `\n` 换行；CRLF 保留 `\r` 在
前一行末尾；列按 UTF-8 字节而非 UTF-16）、候选选择优先级（按 location_id
升序首个有效 definition；否则 declaration 优先于其它 role，同优先级取最小
location_id）、坏行跳过/后继 valid、跨代同裸 id 隔离与 4096/4097 候选上限：
这些由独立 raw SQLite + raw Git `ls-tree -r -l -z`/`show` 原始 blob +
content 字节 oracle 对拍。真实 clean Git A/B/C 语料含同名不同 identity
`shared_name` 两路径、`decl_only_missing` declaration-only、`api_fn`
declaration+definition 选择 definition、CRLF+é/emoji/CJK/UTF-8 字节列、
字面空格/`+`/`%`/Unicode 路径、rename/remove/dirty/CURRENT 隔离；
独立 raw SQLite 注入**明确标注非 Git 源**的 `../outside.c` 文件行与
controlled metadata 覆盖 definition 优先/同优先级稳定 location id/任意 raw
role/坏行不丢合法后继/全坏行与 orphan/empty 区分 unknown 404/跨代同裸 id
900001/opaque 控制符 NUL 身份与空/null container/负及 i64MAX location id/
i64MAX symbol id，及 4095/4096/4097 候选边界（4096 行内末行 definition 成功、
4096 declaration-only 成功取首 declaration、4097 行即使已有 declaration 也
是独立 500 `symbol_location_limit_exceeded`、第 4097 行之前已有 definition 时因
提前停止成功、4096 坏行+第4097行 definition 仍限流）。真实 HTTP 覆盖严格两参数/一次解码/encoded key-value/超长 leading zeros/i64MAX 与 overflow/
错 pin 先于 symbol_id 优先级/CURRENT 非回落/HEAD 405+Allow GET 空 body/
其它方法 405/capabilities 与旧 symbols/name-prefix/
refs/relationships 回归；404 not_found、200 无位置（无 location 字段）、
4097 独立 500 `symbol_location_limit_exceeded`（retryable=false 安全文案）、
通用 sanitized 500 走既有 Rust mapping 单测（不伪造不可达 storage 500）；
schema/helper 双负控与 schema 合法但 helper 拒绝（字节超限/孤立 surrogate/
start>=end/end_line/同行 end_col/float）及 locally legal 但 oracle-only
替换（path/role/bytes/location_id/identity/snapshot/symbol_id/status/
wrong candidate/跨代 id）；实际 LF generation id（Linux/macOS 非 NTFS 复制
重命名 generation 目录/manifest/SQLite meta 为 `old+"\nretained"`，
CURRENT 不动）一次编码 `%0A` raw pin 200、空格包裹/纯空白/双编码 `%0A` 409、
空 pin 400、HEAD 405 且 helper raw pin context 对拍，Windows 跳过该文件系统
敏感用例。范围仅既有接口契约 docs/schema/Python tests，无生产行为变化；
4097 的 HTTP 500 映射由既有 Rust 单测覆盖。复现：
`XREF_BIN=target/release/xref python3 tools/test_api_v1_schema.py
SymbolLocationContractHttpSchemaTest -v`。


## 8.5.1 `GET /api/v1/symbols/details`（#286 固定快照符号 details 有界读取）

默认只读 HTTP sibling，薄转发到 #284 `Searcher::symbol_details`：按显式固定
快照 pin 与 `symbols.id` 主键读取已选择符号的持久化 metadata，并在同一 pin
下返回按 `symbol_locations.id` 严格升序的有界原始地点列表。它不按名称/别名
猜符号、不读 `CURRENT`/live HEAD/工作树/cwd、不做其他 generation fallback、
不自动切换代、不扩展 retained/activation 行为，也不改 #104/#105
`GET /api/v1/symbols/location`、其他 route、CLI/Web/MCP/context、导入、
索引格式或 schema migration。必须显式传入 `snapshot_id`/`symbol_id`，不能以
origin/repo/project/path/cursor/session/name 代替身份；成功结果可能是
partial，绝不把有界窗口称为全部定义/声明，无 cursor/自动分页。

**请求**：`GET` 严格白名单仅接受必填 `snapshot_id`、`symbol_id` 与可选
`location_limit`、`max_output_bytes`、`max_source_read_bytes`（key/value 均
严格一次 form/percent decode + 有效 UTF-8 校验，不写回、不二次解码；未知
key、重复 decoded key/编码变体、畸形 percent/非法 UTF-8 均 typed 400）。
`+` 按标准 form 解码为空格，字面 `+` 需 `%2B`。`snapshot_id` 缺失/空为 400
（仅 Rust `is_empty`，不 trim）；任何非空 raw pin 按字节字面与已加载快照
比较，不 trim/不回落，错误/旧/非驻留/CURRENT/空格包裹/LF pin 都是 `409
snapshot_mismatch`（在 `symbol_id`/options 解析前），合法加载的含 LF/CR/
空白 generation id 一次编码后可用。`symbol_id` 与 #105 完全一致：严格 ASCII
正十进制 i64（1..=9223372036854775807；前导零按数值解析，缺/空/0/负/`+1`/
`%2B1`/小数/hex/科学计数/空白/NUL/非 ASCII/溢出均 400，不 clamp）。

options 缺省沿用库默认 `location_limit=20`、`max_output_bytes=262144`、
`max_source_read_bytes=8388608`；硬上限分别为 100 / 262144 / 67108864。
只接受非空 ASCII 十进制正整数，0、符号/小数/空白/溢出/超上限均 typed 400
且绝不 clamp。

**响应**：HTTP 200 使用闭集 24 字段
`docs/api/schemas/symbol-details-response.schema.json`，完整保留 #284
`SymbolDetails` 公开字段：固定 `snapshot_id`、`symbol_id`、`scheme`、`key`、
可空 `raw_symbol`、`lang`、`name`、`kind`、可空 `container`/`signature`/
`params`/`scope`、`origin`、`confidence`、`is_local`、`internal_linkage`、
`locations`、`locations_status`、可空 `partial`、`work`、`output_bytes` 及
options 回显 `location_limit`/`max_output_bytes`/`max_source_read_bytes`。
metadata 是选中 symbols 行原样持久化值（nullable 字段如 `raw_symbol`/
`container`/`signature`/`params`/`scope` 缺省即 JSON null，不从名称/源码
合成）；symbol 行 `origin`/`confidence` 不是每个 location 的归属。
每个 location 独立闭集 12 字段：`location_id`、`file_id`、`path`、原始
`role`、原始 `origin`/`confidence`、0-based UTF-8 半开字节区间
`start_byte`/`end_byte`（`start_byte < end_byte`）及原始存储的 1-based 行号/
**1-based UTF-8 字节列** `line`/`col`/`end_line`/`end_col`（不是 UTF-16；
CRLF 保留 CR 在前一行；Unicode/emoji 按 UTF-8 字节计）。location 按
`location_id` 严格升序、不过滤 origin、不折叠同坐标不同 role/origin、
不推断/补齐坐标；`file_id` 为 signed i64，坐标/u32 边界与算术可行性由
schema/helper/真实 oracle 校验。`locations_status` 三态互斥：
`no_stored_locations`（已知 handle 如 external/placeholder/空符号，
`locations=[]`、访问/候选行为 0、`partial=null`）、`no_readable_location`
（有候选行被访问但无可读结果，`locations=[]`、`work.location_rows_accessed>0`，
须结合 `partial`/`work` 区分 invalid/预算原因，不等于全图无定义）、
`located`（至少返回一条有效 location，仍可能 partial）。未知 `symbol_id` 为
item-free `404 not_found` 错误 envelope，与上述 200 状态严格区分。

`partial` 非空时闭合 `reason`/`location_rows_accessed`/
`invalid_location_rows_skipped`/`locations_returned`/
`has_more_location_rows`，并与 `work` 完全一致：
`location_limit`（K+1 lookahead 观察到至少一条未读 raw 行，`has_more=true`、
访问 K、候选 K+1，尾数未知）、`output_byte_budget`（下一条完整有效
location 放不下 `max_output_bytes`，整条省略绝不截断字符串，`has_more=false`）、
`source_read_budget`（新文件 line-start index 将超过
`max_source_read_bytes`，`has_more=false`，同文件多行复用一次缓存且只计费
一次实际 pinned 字节）、`invalid_location_rows`（窗口读完但跳过 invalid/
malformed 行，`has_more=false`；包含行级 SQLite 列类型/非法 UTF-8 TEXT
解码失败，邻接合法行仍保留）。`work` 闭合 11 字段：
`algorithm="sqlite_symbol_details_locations_index"`、
`symbol_rows_accessed=1`、`location_rows_accessed`、`candidate_rows_read =
location_rows_accessed + has_more_location_rows`、`invalid_location_rows_skipped`、
`locations_returned`、`has_more_location_rows`、`line_indexes_built`、
`line_index_bytes_scanned <= max_source_read_bytes`、`sqlite_vm_steps`、
`output_bytes`。helper 还强制 #284 可证的最小结构约束：每个返回 location
的 `file_id` 都要求一次 pinned file line-start 扫描，故
`line_indexes_built >= 返回 location 的 distinct file_id 数`、
`line_index_bytes_scanned >= 每个返回 file_id 的最大 end_byte 之和`；
`line_indexes_built` 不得超过返回/invalid 行可归属的 distinct `file_id`
数（`output_byte_budget` 停止的那条有效候选可额外 +1）；`sqlite_vm_steps > 0`；
`location_limit`/`invalid_location_rows`/完整窗口满足 `returned + invalid =
accessed`，`output_byte_budget`/`source_read_budget` 停止恰好留 1 条未归因
`accessed` 行。这些只是结构一致性最小约束、不是来源认证；真实来源仍由
独立 raw SQLite/content pack/fixed Git blob oracle 验证。`output_bytes`/
`work.output_bytes` 是 **compact core JSON**
（仅 snapshot_id..locations 17 个核心字段，库声明字段序、无空白、原始 UTF-8
转义）的精确 UTF-8 字节数，不含 `locations_status`/`partial`/`work`/
options 或 HTTP wrapper/envelope 字节；helper 独立复算对拍且
`output_bytes <= max_output_bytes`。metadata-only 投影都放不下时返回 typed
`500 symbol_details_output_byte_budget_too_small`（`retryable=false`，绝不
返回截断载荷），不是 partial 200。错误绝不泄露原始路径/来源：通用 `Storage`/内部失败映射为脱敏 `500 internal`（无 SQL/本地
路径/库错误原文），invalid options 映射 typed 400，pin mismatch 409，未知
404；全部使用既有 `{error,code,retryable}` envelope 与 `503 busy`/
admission/worker 语义。

**HEAD/capabilities**：显式 `HEAD` 恒 `405 Method Not Allowed` + `Allow: GET`
+ 空 body，零 query 解析/DB 查询/副作用；其他非 GET 方法 405。
`/api/v1/capabilities` 仅新增 `endpoints[]` 中的
`/api/v1/symbols/details`，不新增 feature key/limit，也不改已有项语义；
默认 37 endpoints / 35 features / 76 limits（#283/#285 可选 mount 路由同时
启用时最多 39/37/76；再加 optional mount-diff 为 40/38/76），绝不暴露 roots/mappings/路径。范围仅 HTTP/default
只读与契约/测试；无 CLI/Web/MCP/context、retained 扩张、导入、index format/
schema migration、graph/call 推断或部署/授权扩大。

**测试与契约**：#286 在 `crates/xref-server/tests/symbol_details.rs`
（真实临时 Git + L1/SCIP 两 origins、固定 A/B SHA 与 dirty C、独立 raw
SQLite/content pack/raw Git blob oracle 对拍真实 loopback TCP JSON、strict
query/HEAD/POST、K=1/default/max/超 max、output bytes/core 边界、source read
budget/同文件 cache、invalid/malformed 行列邻接合法行与全坏、metadata typed
500/storage sanitized、partial reasons 分离）+
`crates/xref-server/src/lib.rs` 映射/admission 单测覆盖；Python
`tools/test_api_v1_schema.py` 的
`check_symbol_details_data_semantics`、schema/OpenAPI/negative controls 与
`SymbolDetailsContractHttpSchemaTest`（真实 CLI serve + loopback TCP、真实
SCIP 两 origins/原始 byte 列/A-B-dirty/work 与独立 oracle 对拍）共同验证。
复现：`cargo test --locked -p xref-server --test symbol_details -- --nocapture`、
`cargo test --locked -p xref-server --lib symbol_details -- --nocapture`、
`XREF_BIN=target/release/xref python3 tools/test_api_v1_schema.py
SymbolDetailsContractHttpSchemaTest -v`。明确限制：仅固定快照单符号详情与
有界 location 列表；不返回未持久化 documentation/推断签名/图边，不做
origin filter、cursor/session/自动续页、跨代 fallback、retained/activation/
CLI/Web/MCP/context；partial 结果不代表完整定义/声明集合；真实 oracle 只
覆盖公开临时夹具与合成注入边界。

## 8.5.2 Web 固定快照选中符号 details 面板（#291）

纯 Web 只读消费 `GET /api/v1/symbols/details`，不改本文件任何 API/索引/授权/
MCP/graph 契约。在现有 Symbol prefix/substring/qualified 已绑定固定快照的
候选结果行旁提供显式可键盘访问的 `Details` 操作与 `.symbol-details-panel`；
保持既有 `.hit` 打开位置/选定义、Tab/Arrow/Home/End/Escape 快速导航、历史与
raw role 文件上下文。仅主动选择候选才向候选响应的固定 pin + 确切 safe
positive `symbol_id` 发一次 GET（query 仅 `snapshot_id`/`symbol_id`）；不按
名称重查、不隐式 CURRENT、不自动续页/请求所有候选；非安全整数不发送舍入
请求也不渲染成真实 handle。Capability 仅来自 `capabilities.endpoints` 包含
`/api/v1/symbols/details`，缺失显示明确不可用且零请求、不猜支持。200 闭集
24 字段响应先本地严格校验 pin/id/必要结构/身份与 #286 work/partial 守恒
（candidate/accessed/has_more、returned+invalid<=accessed、partial 归因与预算
恰一未归因行、VM>0、line-index 最小证据/可归因上界、按字段顺序重算精确
compact core output_bytes）再显示；按 #286 原始 nullable
metadata、symbol origin/confidence、per-location 原始 role/origin/confidence
分别展示（同坐标不同 role/origin 不合并），区分 `located`/
`no_stored_locations`/`no_readable_location`、404 未知、409 pin mismatch、
typed 后端失败与结构不符；显示 bounded returned/partial 四类 reason/已访问
work/options 且无确切总数时不冒充完整；`line/col` 明确为 1-based UTF-8 byte
column（非 UTF-16），`start_byte/end_byte` 只展示事实。面板/请求绑定候选与
固定上下文，重复 pending 不重发，关闭/换候选/切搜索或版本/Back/Forward/
刷新后迟到结果或错误不能覆盖新面板。测试由 `web/tests/web-symbol-details.spec.ts`
hermetic 与 `web/tests/web-symbol-details-real.e2e.ts`（真实临时 Git A/B +
严格导入两个 SCIP origins + L1 + >20 locations 有界 partial，直连 #286 JSON
逐字段对拍、固定 pin 一次 GET、旧代/dirty live 隔离、原导航回归）覆盖；详见
`docs/web-symbol-details.md`。

## 8.6 Web 显式「Symbol name prefix」模式与选中定位（#106）

纯 Web 路径（`web/src/main.ts` / `index.html` / `style.css`），复用 #103
候选与 #105 单身份定位 HTTP；不改后端、旧全文/文件名/路径搜索入口或新的
URL 协议，不做按键自动补全、模糊/qualified 查询、分页、全候选/多定义展开
或跨仓。模式沿用既有 `?q=...&mode=...&snapshot_id=...` URL 规则：
`mode=symbol-prefix`，`#search-mode-symbol-prefix` 标签 `Symbol name prefix`。

- **双 capability 门禁**：仅当 `features.symbol_name_prefix_top_k === true`
  **且** `features.symbol_location_by_id === true` 才展示可用 option；任一
  缺失/能力请求失败时 option `disabled hidden`，直接访问
  `?q=...&mode=symbol-prefix` 显示可见 `.symbol-prefix-unavailable`
  （同时提及两个 feature 名与 no-fallback），对 #103/#105/旧
  symbols/search/files 等零请求，不降级或替换为其它模式；Full/File path/
  Exact filename/Filename prefix/Path prefix 等旧入口保持不变。
- **显式提交只调 #103 一次**：`runSearch` 对 `symbol-prefix` 只发
  `GET /api/v1/symbols/name-prefix?snapshot_id=<requestPin>&prefix=<prefix>`
  （严格两参数，无 `limit`/offset/cursor/budget，使用服务端默认 K=20）；
  `prefix` 只经一次 `encodeURIComponent`，保持原始字面（不 trim、不改大小写、
  不做 Unicode 归一化；空格、中文/`é`、`%`/`_`/`*` 均普通字符；输入原样进
  URL 的 `q`）。固定模式提交与 #88/#91/#98 一样把捕获的 `requestPin` 写入
  历史 `?q=...&mode=symbol-prefix&snapshot_id=...`；历史恢复/刷新到旧 pin
  时沿用 `.snapshot-unavailable` 且零候选请求，Enter 不会隐式迁移到当前代。
- **候选展示**：`.symbol-prefix-hit` 原生 button 按 #103 返回顺序逐项渲染
  `entries`（不合并同名、不本地重排、不查未选候选位置）；`.ln` 显示 `kind`，
  `.tx` 显示 `name · lang <lang|—> · <scheme> · container <container|—>`，
  行上带 `data-symbol-id`/`data-name`/`data-kind`/`data-lang`/`data-scheme`/
  `data-container`/`data-snapshot-id`。`truncated=true` 时显示
  `.symbol-prefix-truncated`（说明默认 K 截断、无 Load more/分页），无
  `.search-more`；空结果显示 `.symbol-prefix-empty`；候选失败显示
  `.symbol-prefix-error`（`data-http-status`/`data-error-code`；400 为
  `Invalid symbol name prefix`、409 说明无 CURRENT 兜底、500 通用失败），
  不切到旧 `/api/v1/symbols`、全文或同名匹配。
- **选中后只调 #105 一次**：点击或键盘 Enter 明确选择某候选后，仅发送
  `GET /api/v1/symbols/location?snapshot_id=<候选响应的 snapshot_id>&symbol_id=<候选十进制 symbol_id>`
  （严格两参数；同一在途选择重复激活不重复发请求；不同候选或失败后重试可
  再发）。响应必须与候选的 `snapshot_id`、`symbol_id`、`name`、`scheme`、
  `kind`、`lang`、`container` 全匹配，否则按通用失败 `502
  symbol_location_mismatch` 丢弃且不打开文件。选中的请求不递增
  `searchRequestSeq`/`viewEpoch`/`detailEpoch`、不写 URL/history/stats；仅
  在 `located` 成功后调用既有固定快照 `openFile`（它才推进视图意图与历史）。
- **located 复用固定快照文件视图**：符号入口调用 `openFile` 时使用延迟提交
  （`deferViewCommit`）：在固定 pin 的 `/api/v1/file` 成功返回前不递增
  `viewEpoch`/`detailEpoch`、不清空 xref/候选/原视图；只有文件成功才提交
  固定快照文件视图。首次 `/api/v1/file` 失败（如临时 503）由符号入口层显示
  `.symbol-location-message.symbol-location-error.symbol-location-file-error`
  （`role=alert`、`data-failure-stage=file`、`data-http-status`/
  `data-error-code`，`Symbol file open failed ... retry or choose another
  candidate`）并保留候选列表、可重选重试、保留原 pin/URL/history；在途期间
  查询/模式/快照/文件/历史变化通过符号入口 token 失效不提交迟到的文件响应。
  普通文件入口仍保持既有 `openFile` 失败语义（结果区替换为错误），不由本
  入口改变。按响应 `location.path` 与 1-based
  `location.line` 打开（内部转为 `openFile` 的 0-based line，URL 记录
  `line=<1-based>` 与文件 pin 为候选原 `snapshot_id`）；不传 `char`、不做
  字节列高亮、不做 UTF-16 转换、不使用 `start_byte/end_byte` 计算列。文件
  视图在 `#filebar` 下方新增 `#symbol-location-context` 横幅，显示
  `Selected symbol: <name> · role <raw role> · <kind> · lang ... · container
  ... · line <line> · symbol <id> · snapshot <pin>`，`.symbol-location-role`
  原样显示存储 role（`declaration` 绝不写成 `definition`），并带
  `data-symbol-role`/`data-symbol-id`/`data-snapshot-id`/`data-line`/
  `data-path`；该 role 横幅是选择上下文，不新增 URL 参数，刷新/直接打开文件
  URL 不重建、旧入口打开文件不带此上下文且横幅隐藏。键盘 Enter 仅在明确
  键盘意图且行仍保持焦点时把焦点交给编辑器；鼠标点击、焦点已移走或迟响应
  均不抢焦点；Tab 不拦截，原生行按钮与既有 Arrow/Home/End/Esc 列表键盘导航
  兼容。
- **no_readable_location 与错误分流（均保留候选/原文件上下文、不跳代）**：
  - 200 `status:"no_readable_location"`（无 location 字段）→ 追加
    `.symbol-location-message.symbol-location-no-readable`（`role=status`，
    `data-location-status=no_readable_location`、`data-symbol-id`/
    `data-snapshot-id`），说明身份存在但无可读位置、候选保留、不查 CURRENT/
    旧 symbols/同名；不打开文件、不改 URL/history/候选。
  - 404 `not_found` → `.symbol-location-error.symbol-location-not-found`
    （`role=alert`、`data-http-status=404`、`data-error-code=not_found`），
    保留候选、URL/history、stats 不切代，不回落旧接口。
  - 409 `snapshot_mismatch`（含响应 pin 不匹配）→
    `.symbol-location-error.symbol-location-snapshot-mismatch`（`data-http-status=409`、
    `data-error-code=snapshot_mismatch`），明确请求 pin 与 no fallback，并沿用
    既有 `showSnapshotError` 的 stats Reload 提示；候选仍保留、不打开文件、
    URL pin 不变。
  - 其它失败/500（含独立 `symbol_location_limit_exceeded`）→
    `.symbol-location-error.symbol-location-failed`（`data-http-status`/`data-error-code`），
    绝不显示为 no-readable；候选保留、无 fallback 请求。加载中显示
    `.symbol-location-loading`（`role=status`），结束后移除；每次新选择替换上一条
    位置消息。
- **竞态与失效**：独立 `symbolLocationRequestSeq` + `activeSymbolLocationRequest`
  + 捕获的 `searchRequestSeq`/`viewEpoch`/`detailEpoch`/query/mode/pin/候选视图
  对象/行 batch 校验；换查询、换模式（含空草稿 change）、换快照/历史
  Back/Forward、打开文件/目录、409 或清空 xref 时递增/失效并清除正在加载的
  位置消息；迟到的候选或定位/文件响应被丢弃，不覆盖当前视图、不打开文件、不改
  URL/history、不抢已移走焦点。候选请求沿用既有 `searchRequestSeq` +
  captured query/mode/pin/epoch stale 守卫；`symbol-prefix` 首屏另有独立
  `symbolPrefixFirstPage` 身份（requestId/epoch/query/pin/placeholder）并由
  `isStale()` 校验；离开模式（包括空草稿 change 提前 return）由
  `invalidateSymbolPrefixLocation` 取消并移除其 `Searching…` 占位，替换为
  `.symbol-prefix-inactive`（说明需显式重新提交）；切回空草稿不会复活迟到响应，
  无新查询时不误取消其它模式已有视图/在途请求。
- **测试**：`web/tests/xref-nav.spec.ts` 新增 13 项 hermetic 测试（严格两参数/
  默认 K/字面前缀/空态/400/未选候选零定位、候选搜索 409/wrong response pin/500
  显式错误无兜底、declaration/definition raw role 与键盘 Tab/Enter、
  no_readable/404/500/limit/409/wrong pin/wrong identity 错误保留候选与恢复、
  双 capability 任一缺失零请求深链接、迟候选与迟定位跨查询/模式/焦点/切换丢弃
  且同选择在途去重、固定 pin 历史/Back/Forward/旧 pin 零请求、旧 Full/File
  path/Filename prefix 回归；以及 #106 复核 P1/P2 三项：空草稿切出取消迟到
  首屏且切回不复活/显式重提正常、空草稿切换不取消其它模式在途 Full、符号入口
  `/api/v1/file` 首次 503 保留候选可重试且普通文件入口失败行为不变；全套
  `npm run test:ui` **219 passed**）。
  `web/tests/symbol-prefix-real.e2e.ts` 4 项真实 Git A/B 双代 + 实际 TCP
  `xref serve --snapshot` + Chromium 测试：真实 #103/#105 HTTP 逐项对拍
  （同名两 ID 两点位/两行、默认 K=20 截断与字面空格/Unicode/`%_*`、声明/
  定义 raw role、CRLF+`é` 行 2 字节列 14、no_readable 拦截保留候选并恢复、
  双代 rename/remove/add/dirty/CURRENT 隔离、跨 pin 409、旧 pin 链接零请求、
  能力缺失零请求、键盘 Tab/Enter、迟候选/迟定位丢弃）。复现：
  `cd web && XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts symbol-prefix-real.e2e.ts`
  与 `cd web && npm run test:ui`。

## 8.7 Web 符号名前缀输入建议（#107）

纯 Web 输入建议（`web/src/main.ts` / `index.html` / `style.css`），仅服务现有
#106 `Symbol name prefix` 显式模式；不改显式提交（仍无 `limit`）、后端/API、
URL 协议、候选排序，不做模糊、qualified、分页、跨索引或自动补全之外的新入口。

- **启用条件**：必须同时满足双 capability（`features.symbol_name_prefix_top_k
  === true` 且 `features.symbol_location_by_id === true`）、当前视图固定 pin
  可用（`viewPinnedSnapshotMatchesLoaded()` 且
  `effectiveViewPinnedSnapshot() === snapshotId`）、模式为 `symbol-prefix`、
  搜索框聚焦、`!searchImeComposing`、`!snapshotErrorShown`，以及前缀非空、
  无 NUL、UTF-8 字节数 `<= 4096`（`SYMBOL_PREFIX_SUGGESTION_MAX_BYTES=4096`；
  允许 `/`、空格、中文/Unicode、字面 `+%_*`，不 trim、不折叠大小写、不做
  Unicode 归一化；`encodeURIComponent` 异常视为无效）。任一条件不满足时
  零请求、不展示列表、不替换已加载 pin、不回落 CURRENT/同名/全文/旧
  `/api/v1/symbols`。深链接/历史不可用 pin 不自动请求建议。
- **防抖与请求**：`SYMBOL_PREFIX_SUGGESTION_DEBOUNCE_MS=250`、
  `SYMBOL_PREFIX_SUGGESTION_LIMIT=8`；连续输入在每个 250ms 停顿后最多发一次
  `GET /api/v1/symbols/name-prefix?snapshot_id=<pin>&prefix=<literal>&limit=8`
  （严格三参数白名单，无 offset/cursor/name/role 等；`prefix` 只经一次
  `encodeURIComponent` 原样编码；与 #106 显式提交的两参数无 `limit` 明确
  区分）。独立 `symbolPrefixSuggestionSeq` + 捕获 `epoch`/pin 丢弃迟到响应；
  输入/模式/快照/焦点/文件/目录/Back-Forward/clearXref 变化均递增失效并清除
  定时器/列表。IME `compositionstart` 取消 pending 并失效在途，组合期间
  `input`（含 `isComposing` 或已维护 `searchImeComposing`）不调度且零请求，
  `compositionend`+随后 `input` 合并为一次；已维护 `searchImeComposing`
  在 keydown 入口优先短路（含合成 `isComposing=false`/keyCode 13/40）。
- **被动与无副作用**：建议请求/渲染不调用 `recordState`/`pushState`、不写
  URL/history、不递增 `searchRequestSeq`/`viewEpoch`/`detailEpoch`、不改
  stats/已提交结果 DOM/已提交 `.symbol-prefix-hit` 候选与 `.meta`、不查询
  未选候选的 #105 位置；建议在既有搜索输入事件上处理，不新增全局键盘捕获。
- **展示**：`#symbol-prefix-suggestions`（`role=listbox`）内按 #103 原顺序
  渲染最多 8 个 `.symbol-prefix-suggestion` 原生按钮（同名候选不合并、不
  本地重排）；每行 `.ln` 显示 `kind`，`.tx` 显示
  `name · lang <lang|—> · <scheme> · container <container|—>`，带
  `data-symbol-id`/`data-snapshot-id`/`data-name`/`data-kind`/`data-lang`/
  `data-scheme`/`data-container` 与完整 `aria-label`；active 行有
  `.active`/`aria-selected=true` 并同步 `aria-activedescendant`。服务端
  `truncated` 或条目超过 8 时只显示 `.symbol-prefix-suggestion-truncated`
  （说明只取前 8、需细化输入、无 Load more/分页），绝不提供续页/游标；
  空结果隐藏列表并清除 `aria-expanded`；请求失败（400/409/500/wrong
  response pin）显示被动 `.symbol-prefix-suggestion-error`（`role=status`、
  `data-http-status`/`data-error-code`，409 说明无 snapshot fallback），
  不自动重试/回落、不改 URL/history/stats。
- **选中与 #105/#106 复用**：点击建议行或在 active 建议上按 Enter 时，使用
  该建议响应原始 `snapshot_id + symbol_id` 只发一次
  `GET /api/v1/symbols/location?snapshot_id=<pin>&symbol_id=<id>`（与 #106
  共享在途去重；同选择 pending 时不重复发；失败后可重选重试）；响应身份全
  匹配校验、固定 pin `openFile` 延迟提交（`deferViewCommit`/
  `isStillCurrent`）及 `#symbol-location-context` raw role 展示均复用 #106。
  选中时不清空建议列表，成功打开文件时由 `clearXref` 关闭建议；无位置
  `no_readable_location`、404、409、500/limit、文件读取失败均在建议列表内
  显示 `.symbol-location-message`（`status=no_readable_location` 或
  `.symbol-location-error`/`.symbol-location-failed`/`.symbol-location-file-error`；
  另带 `.symbol-prefix-suggestion-status`，加载中带
  `.symbol-prefix-suggestion-loading`），同时保留全部建议行、原 pin、
  URL/history 与重试管线；`409` 仍更新 stats Reload 但不关闭建议/错误。
  建议选中不提前写历史；仅 `openFile` 成功提交时才写文件 URL/history；建议
  选中不请求编辑器焦点（焦点留在输入框或用户已移走位置）。
- **每请求 loading 归属与跨入口接管**：每个定位请求实例拥有自己的 loading 节点
  引用与 `row` `aria-busy` 状态；新请求接管（无论来自手动候选结果入口的
  `resultsEl` 还是建议入口的 `#symbol-prefix-suggestions`）或 `clearXref`/
  失效时，按**请求实例**移除前一个请求的 loading 节点并清除其设置的行忙（两个
  入口的 `messageTarget` 不同，不能只清新入口容器）；`finally` 只移除自己创建
  的 loading 节点，且仅当 `activeSymbolLocationRequest === request`（仍是该行
  当前请求）时才清 `aria-busy`/置空 active。因此迟到的手动 A 响应/finally 不会
  残留 `Locating A…`、不会清掉同一行更新请求的 loading/busy、不会覆盖建议 B
  的成功文件视图或失败提示、不会改变 URL/history/候选与建议列表。
- **键盘与焦点**：建议可见时输入框 Esc 只关闭建议（不清空输入、不 blur、
  不提交）；ArrowDown/ArrowUp 只移动 active（初始无高亮）；Enter 仅在
  `active >= 0` 时选中建议并设置 `suggestionEnterConsumed`，无高亮时仍走
  #106 原显式搜索（两参数无 `limit`）。按住 Enter 的 `repeat=true` keydown
  被消费直到 keyup 或下一次非 repeat keydown 清除守卫，不误提交/误跳。
  Tab 不被拦截，默认移动焦点并触发 `focusout` 撤回建议；焦点离开建议容器/
  输入框同样关闭并失效 pending/在途请求，不抢焦点。慢候选/慢定位/慢文件响应
  在查询、模式、快照、焦点、Back/Forward、其它文件/目录导航后均被丢弃，
  零回落、零迟到视图提交。
- **测试**：`web/tests/xref-nav.spec.ts` 新增 13 项 hermetic（防抖 250ms/
  `limit=8`/字面一次编码/原顺序不合并/8 项上限/截断无 Load more/无副作用；
  键盘/点击两个同名 ID 分别打开各自固定快照位置与 raw role；重复 Enter 守卫；
  双 capability 任一缺失零请求；模式/焦点/空输入/pin 不可用与深链接零请求；
  IME pending/在途/维护标志/合成键；建议请求 409/wrong pin/500 passive 错误；
  no_readable/404/文件 503 保留建议并重试；建议不覆盖已提交 #106 候选结果；
  慢候选跨输入/模式/焦点/历史丢弃；慢定位/慢文件跨另一选择/输入/模式丢弃；
  以及 #107 复核 P2 三项：手动 A 在途→建议 B no_readable→A 晚到无过时提示且
  候选/建议/URL/history 保留、手动 A 在途→建议 B located 成功→A 晚到不残留
  提示或替换文件视图、同手动行旧请求迟到 finally 不清新请求的 loading/busy；
  全套 `npm run test:ui` **235 passed**）。
  `web/tests/symbol-prefix-suggestions-real.e2e.ts` 新增 2 项真实 Git A/B
  双代 + 实际 TCP `xref serve --snapshot` + Chromium 测试：逐字输入触发
  `limit=8` 建议并与真实 #103/#105 HTTP 逐项对拍、同名两 ID 分别定位
  `src/dual_a.c` 行2 / `src/dual_b.c` 行3、声明/定义 raw role、真实
  `/api/v1/file` 首次 503 保留建议重试、Esc/Tab/不可用旧 pin 零请求、
  显式 #106 无 `limit` 手动入口回归。旧 `symbol-prefix-real.e2e.ts` 4 项独
  立复跑通过。复现：
  `cd web && XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts symbol-prefix-suggestions-real.e2e.ts symbol-prefix-real.e2e.ts`
  与 `cd web && npm run test:ui`。

## 8.8 `GET /api/v1/symbols/name-substring`（#109 固定快照符号名子串 Top-K，显式 opt-in）

独立只读路由 `GET /api/v1/symbols/name-substring`（无路由冲突，未占用既有
路径），薄转发到已验收的 #108
`Searcher::symbol_name_substring_top_k(snapshot_id, substring, Some(limit))`
**一次**；不额外扫描、排序、找位置或补结果，也不读取/切换 CURRENT 或工作树。
不改默认搜索、旧 `/api/v1/symbols`、#103 `/api/v1/symbols/name-prefix`
（前缀语义）、#105 `/api/v1/symbols/location`、`/api/v1/refs` 或
`/api/v1/relationships`；不接 Web/MCP/CLI 查询消费者，不做输入建议、分页、
qualified、模糊、跨项目或新索引/schema/`INDEX_FORMAT` 变更。

**显式启用与 loopback 边界**：

- 默认关闭：未启用时路由仍注册，但 `GET` 返回 typed
  `409 symbol_name_substring_unavailable`（`retryable=false`，错误码已加入
  `docs/api/schemas/error.schema.json`），无 `entries`/`outcome`/`work`。
- `xref serve --symbol-name-substring` 显式启用；启用时 `serve()` 在打开任何
  index pool/router **之前**校验 `--bind` 地址必须是 loopback，否则启动立即
  失败（stderr 含 `loopback`），即使索引路径不存在也先报 loopback 错误。
  程序化嵌入可用
  `xref_server::router_with_workers_and_symbol_name_substring(..., true)`；旧
  router 构造函数保持默认关闭。
- 该边界复用现有 opt-in/loopback 服务边界，但路由自身不改变旧接口默认行为。

**请求**：严格只接受 `snapshot_id`、`substring`、可选 `limit` 三个参数。

- **严格三参数白名单与一次编码**：key 与 value 都严格 percent-decode 一次 +
  有效 UTF-8 校验，只判定不写回，不二次解码。未知参数（含 `offset`/
  `cursor`/`prefix`/`name`/`role`/`path` 及编码 key）、重复 decoded key（含
  编码变体）、畸形 `%`、非法/截断 UTF-8 一律 typed `400 bad_request`。
  `substring` 经一次 form/URL 解码后原样按 UTF-8 字面使用：**不 trim、不折叠
  大小写、不做 Unicode 归一化（NFC/NFD 不同字节保持不同）**，空格字面；
  `+` 按 form 解码为空格，字面 `+` 用 `%2B`，字面 `%` 用 `%25`；`%`、`_`、
  `*`、`+` 均为普通字符（非通配符）。
- **子串校验（沿用 #108 判据）**：`substring` 缺失/空串、含 NUL（如
  `%00`）、超过 4096 UTF-8 字节映射 `400 bad_request`，不 clamp；4096 字节
  边界合法。
- **`limit`**：严格十进制整数，默认 20，范围 `1..=100`，不 clamp；`0`、`101`、
  空、非数字、`+1`/`%2B1`、小数、负数、前导空格/溢出、重复参数均
  `400 bad_request`。
- **pin 优先**：`snapshot_id` 必填且非空（缺失/空为 `400 bad_request`）；与
  当前已加载快照不一致（含旧 pin）为 typed `409 snapshot_mismatch`，由
  `check_snapshot` 在 `limit`/`substring` 取值校验和库查询之前判定；错 pin
  同时带非法 `substring`/`limit` 仍为 409。绝不切 CURRENT、读工作树或回落。
- **错误映射**：库 `InvalidSubstring`/`InvalidLimit` → `400 bad_request`；
  `SnapshotMismatch` → `409 snapshot_mismatch`；`Storage`/库内部错误 →
  通用 `500 internal`（`retryable=false`，响应不含 SQL、路径、库错误原文）。
- **HEAD**：显式 `HEAD` handler 返回 `405 Method Not Allowed` +
  `Allow: GET`、空 body，不提取 query、不执行数据库查询、零副作用；随后 GET
  结果不变（禁用状态下同样 405 而非穿透 GET）。

**返回（200）**：精确 5 个顶层字段：`snapshot_id`（实际已加载 pin）、
`substring`（回显字面 UTF-8）、`limit`（生效 K）、`entries[]` 与明确三态
`outcome`：

- `entries[]` 每项只含 #108 身份字段
  `symbol_id,name,scheme,kind,lang,container`（SQL NULL 时为 JSON `null`），
  按 `name` UTF-8 字节升序再 `symbols.id` 升序；同名不同身份不合并；不
  join/返回/伪造位置，不按可导航性过滤。
- `outcome` 原样透出 #108 三态，绝不压平：
  - `"complete"`：有序游标读尽，无更多匹配；**完整空结果**为
    `entries: []` + `outcome: "complete"`；
  - `"truncated"`：已观察到第 K+1 个匹配，`entries` 为前 K 个，可证还有更多；
  - `"budget_exhausted"`：独立扫描预算 4096 行先到，`entries` 为预算内已看到
    的匹配（可为空，也可在预算结束前有命中），**是否还有更多未知**。即使
    `entries` 为空也**不是“查无此符号”**，绝不被映射成 404 或 `complete`。
- 不返回 `total`/`cursor`/`next_cursor`/`work`/`SymbolSubstringTopKWork`/
  位置字段；`budget_exhausted` 仍为 HTTP 200 部分结果。

**Capabilities**：`endpoints` 包含 `/api/v1/symbols/name-substring`；
`features.symbol_name_substring_top_k` 与顶层 `symbol_name_substring.enabled`
如实区分禁用/已启用；`limits` 增加
`symbol_name_substring_limit_default=20`、
`symbol_name_substring_limit_max=100`、
`symbol_name_substring_max_bytes=4096`、
`symbol_name_substring_scan_rows=4096`；顶层 `symbol_name_substring` 对象
固定声明 `loopback_only=true`、`scan_row_budget=4096`、
`covers_large_index_full_scan=false` 与 `limitation` 文案，明确独立扫描上限
4096 行以及**未覆盖大库全量**（不是大库无扫描/全量字面搜索，`budget_exhausted`
为部分结果）。既有 `symbol_name_prefix_top_k`、`symbol_location_by_id`、
`symbols_limit_max` 等字段保持不变。

**测试与复现**：

- `crates/xref-server/tests/symbol_name_substring.rs` **4 passed**：
  - `symbols_name_substring_disabled_by_default_is_typed_unavailable_and_head_405`
    （默认关闭 typed 409 unavailable、HEAD 405+`Allow: GET`、capabilities
    禁用态与 4096/未覆盖大库限制声明、旧 symbols 路由不变、CURRENT/
    generations 不变）；
  - `symbols_name_substring_matches_library_oracle_strict_query_and_regressions`
    （真实临时索引与 #108 库逐项对拍完整 JSON/字段/顺序：完整空结果
    `complete`+[]、K/K+1/默认 20/max 100、25 个同名异身份不合并、字面
    大小写/Unicode NFC/NFD/中文/空格/`%_*+`/`+` 与 `%2B`/`%25`/`%2525`
    一次编码、orphan 无位置、4096 边界合法、非法子串/limit、缺/空/错 pin
    （错 pin 先于输入校验 409）、严格三参数白名单 400、HEAD 405 零副作用
    后 GET 不变、旧 symbols/refs/relationships/name-prefix/location 回归、
    CURRENT/generations 不变、capabilities 启用态与限制）；
  - `symbols_name_substring_budget_exhausted_is_partial_not_no_such_symbol`
    （插入 4096 个 `aaa_*` 后接 `zzz_needle_late`：直接 DB 证明匹配真实存在
    且位于前 4096 行预算外；查询 `needle_late` 返回 200 +
    `outcome:"budget_exhausted"` + `entries:[]`，绝不 404/complete；查询
    `aaa_0001` 预算结束前有命中仍为 `budget_exhausted`；`aaa_` limit 20 提前
    K+1 为 `truncated` 且 scanned_rows < 4096；全部与 #108 库 oracle 逐项
    对拍）；
  - `symbols_name_substring_storage_failure_is_sanitized_500`（真实路由删除
    `symbols` 表触发存储错误 → 500 `internal` 脱敏，不泄露 `no such table`/
    SQLite/SQL/索引路径，无 entries/outcome/work）。
- `crates/xref-server/src/lib.rs` 单测
  `symbol_name_substring_error_mapping_splits_400_409_and_sanitized_500`
  **1 passed**（InvalidLimit/InvalidSubstring→400、SnapshotMismatch→409、
  Storage 注入 SQL/路径/密钥→500 `internal` 脱敏且 JSON/消息不泄露原文、
  三态 outcome 字符串精确映射）。
- `crates/xref-cli/tests/symbol_name_substring_serve.rs` **3 passed**：
  - `cli_serve_symbol_name_substring_requires_loopback_and_explicit_opt_in`
    （`--symbol-name-substring` 搭配非 loopback `--bind 0.0.0.0` 在 pool/router
    打开前失败，且不存在索引也先报 loopback；默认关闭 capabilities/typed 409
    unavailable/HEAD 405/旧 symbols、name-prefix 可用；显式启用后
    capabilities 开启、GET 与 #108 库 oracle 对拍、HEAD 405 后 GET 不变）；
  - `cli_serve_symbol_name_substring_real_git_two_generations_oracle_and_errors`
    （真实 Git A/B/C + 实际 TCP `xref serve --snapshot` + #108 库 oracle：A/B
    rename/remove/add 逐代对拍、完整空结果、K/K+1、同名 25 身份、Unicode/
    空格/字面字符一次编码、脏工作树隔离、A/B 互用错 pin 与 pin C 409、非法
    参数 400、旧 symbols/refs/relationships/name-prefix/location 回归、CURRENT
    与 generation 目录不被请求改写）；
  - `cli_serve_symbol_name_substring_budget_exhausted_real_tcp`（真实 Git A/B
    + 实际 TCP `xref serve`：同一小代 A 查询为 complete+[]；大代 B 注入
    4096 行后 `zzz_needle_late` 预算外确有匹配，查询 `needle_late` 得 200
    `budget_exhausted`+[] 非 404/complete，`aaa_0001` 命中在预算内仍 partial，
    `aaa_` limit 20 为 truncated；全程与 #108 库 oracle 及直接 DB 真相对拍）。
- 复现：
  - `cargo test -p xref-server --test symbol_name_substring -- --nocapture`
  - `cargo test -p xref-server --lib symbol_name_substring_error_mapping -- --nocapture`
  - `cargo test -p xref-cli --test symbol_name_substring_serve -- --nocapture`
  - `cargo test -p xref-index --test symbol_name_substring -- --nocapture`
  - `cargo test -p xref-index --doc`

### #237 契约 formalize（OpenAPI / Draft 2020-12 schema / 独立语义校验 / oracle 边界）

#237 仅 formalize 既有 `GET /api/v1/symbols/name-substring`（不改生产 Rust/
default/retained/CLI/MCP/Web/索引/其它路由），补充：

- **OpenAPI**：新增既有 path `/api/v1/symbols/name-substring`（operationId
  `getSymbolsNameSubstring`；paths 29→30）；`snapshot_id` 必填 string
  minLength=1；`substring` 必填 string minLength=1/maxLength=4096（code-point
  上界；实际库/helper 按 UTF-8 bytes）、NUL-free pattern；`limit` 可选
  integer 1..=100 default20（实际严格 ASCII decimal 解释）；响应 200 引用
  `symbol-name-substring-response.schema.json`，400 `bad_request`，409 enum
  `[symbol_name_substring_unavailable, snapshot_mismatch]`，500 `internal`
  脱敏，503 busy。
- **实际优先级准确说明**：extractor 后先执行 strict 三参数 validator 再检查
  disabled。默认禁用时：合法 strict query（含缺失/空 `snapshot_id`、任意
  `substring`/`limit` 值或缺失）→ 409 `symbol_name_substring_unavailable`；
  unknown/duplicate decoded key（含编码变体）/malformed percent/UTF-8 仍先
  400 `bad_request`。启用后：`snapshot_id` 缺失/空（仅 Rust `is_empty`，不
  trim）→ 400；任何非空 raw pin（含纯空白/NBSP/padded/换行/旧/错）按字节
  原样比较不等 → 409 `snapshot_mismatch`，先于 `substring`/`limit` 校验和库
  查询；`substring` 缺失/空/NUL/超过 4096 UTF-8 bytes → 400（4096 bytes ASCII/
  多字节合法；一次 form 解码，`+`→空格、`%2B` 字面+、`%25` 字面%、`%2525`
  →`%25`，不 trim/大小写折叠/NFC NFD 归一/SQL LIKE/glob/regex；literal
  `%_*+`/空格/中文/emoji/case）；`limit` 严格纯 ASCII 十进制数字（不接受
  `+1`/`%2B1`/空白/小数/负/溢出；leading zeros 含长零串按数值解析），默认
  20、1..=100、不 clamp。HEAD 显式 405 + `Allow: GET` + 空 body（禁用/
  malformed 亦 405；零 extractor/DB/副作用，GET 结果与 CURRENT/generations
  不变）；其他方法 405，实际 `Allow: GET,HEAD`。
- **成功 schema** `docs/api/schemas/symbol-name-substring-response.schema.json`：
  Draft 2020-12 闭集 5 顶层字段 `snapshot_id,substring,limit,entries,outcome`
  （无 total/cursor/next_cursor/work/locations/file_id）；entry 闭集 6 字段
  `symbol_id,name,scheme,kind,lang,container`：`symbol_id` SQLite signed i64
  全域，name/scheme/kind/lang 不透明 TEXT NOT NULL UTF-8 字符串（不添加
  builder-only 长度/控制/NUL 限制），container 可 string 或 null（不 join/
  伪造位置）；entries 按 `(name UTF-8 bytes, symbols.id)` 升序且 symbol_id
  唯一，保留同名异身份/orphan/external/no-location，每条 name 字面包含
  substring，len<=limit；`outcome` enum `complete/truncated/budget_exhausted`，
  `truncated` 要求 len==limit 且非空（schema `allOf` minItems1 + helper）。
- **三态与 4096 硬预算精确边界（按 #108 源码 oracle）**：单次有序 cursor
  `ORDER BY name ASC, id ASC LIMIT 4096` 逐行字面 `contains` 过滤；读到第
  K+1 个匹配（≤4096 行内）先判 `truncated`（entries 前 K 个）；否则扫描到
  4096 行在取下一行前判 `budget_exhausted`（即使第 4096 行是表尾最后一行，
  故总行数恰 4096 也非 complete；总数 ≤4095 才可能 complete；第 4097 个
  匹配不可见；空 entries 的 budget_exhausted 不是 no-match/404/complete）；
  恰 K 个匹配且无 K+1 可 complete（含 len==limit）；0..=K entries 的
  budget_exhausted 为合法部分结果；independent helper/oracle 对完整 rows
  复算精确 outcome/entries。
- **Python helper/oracle**：`tools/test_api_v1_schema.py` 的
  `symbol_name_substring_oracle`（排序/4096 budget 前置检查/K+1 lookahead）
  与 `check_symbol_name_substring_data_semantics`（本地可证闭集/UTF8 含
  孤立 surrogate 拒绝/安全 generation/请求 pin 与 substring echo/严格 limit
  context/entries i64+opaque+nullable/literal contains/顺序唯一 id/len<=limit/
  outcome-truncated 耦合 + 可选 raw SQLite symbols rows 精确 oracle）。本地
  helper 不宣称仅凭响应证明实际 symbols 行来源、扫描终止/outcome 真值、候选
  完整性或 work 次数；需独立 raw SQLite rows oracle 加真实 Git raw blob/
  ls-tree 证据，合成 metadata 明确标注。500 storage fault 不人为制造（现有
  Rust 单测覆盖脱敏 mapping）。
- **新增 Python 测试** `SymbolNameSubstringContractHttpSchemaTest`（4 项）：
  1. `test_openapi_schema_info_static_contract_oracle_boundaries_and_mutations`：
     OpenAPI 30 路径/参数/错误码/描述、schema 静态正负控、helper 本地/
     oracle-only 替换、Unicode/控制/null/i64 极值/同名、4096-byte 多字节
     边界与纯 oracle 4095/4096/4097 三态边界；
  2. `test_real_git_abc_raw_blob_sqlite_oracle_tcp_enabled_disabled_and_regressions`：
     真实 clean Git A/B/C（134+ 符号含 130 bulk、重复同名身份、A/B/C 符号
     增删、live HEAD E 与 dirty/untracked worktree）raw `ls-tree`/blob 包含
     符号证据 + raw SQLite symbols rows oracle exact JSON/bytes；真实 TCP 默认
     禁用 capabilities/409 unavailable/strict 400 优先/HEAD 405/POST 等 405/
     HEAD 后 GET 不变；显式 `--symbol-name-substring` 启用（非 loopback `--bind`
     在打开 index/pool 前拒绝，即使 index 路径不存在）；启用后 A/B/C pin 查询、
     大小写、K=1/20/100/leading zeros、一次编码/编码 key、缺/空/空白/padded/
     wrong pin 优先级与错误、4096/4097 ASCII/多字节 substring、非法 limit/
     严格 query、legacy `/api/v1/symbols` 与 `/api/v1/symbols/name-prefix`
     回归、CURRENT/指纹只读；
  3. `test_synthetic_budget_4095_4096_4097_tristate_and_empty_partial_real_http`：
     明确标注合成可加载 SQLite metadata（复制 generation 注入 symbols）：真实
     TCP 验证 4095 complete/nohit/末行命中/K+1、4096 budget_exhausted 含表尾
     命中/K/K+1、4097 行外真实匹配 `zzz_late` 返回空 budget_exhausted、第
     4096 行 K+1 truncated 优先、恰 K 无 K+1 4096 budget_exhausted、4095 恰 K
     complete，全部与 raw SQLite rows oracle/schema/helper 对拍；
  4. `test_synthetic_unicode_literals_containers_ids_and_same_name_identities`：
     合成 Unicode NFC/NFD/中文/emoji、literal `%_ *+`/空格一次解码、NUL/空/
     null container、i64 min/0/max id 排序、同名异身份保留，真实 TCP schema/
     helper/oracle 精确 bytes。
  既有 Rust 回归保持：`symbol_name_substring`、lib error mapping、
  `symbol_name_substring_serve`、index `symbol_name_substring` 等由 CI/独立
  验收复跑。复现：
  `XREF_BIN=target/release/xref.exe python tools/test_api_v1_schema.py SymbolNameSubstringContractHttpSchemaTest -v`。

## 8.9 Web 显式「Symbol substring」模式与选中定位（#110）

纯 Web 路径（`web/src/main.ts` / `index.html`），复用 #109
`GET /api/v1/symbols/name-substring` 候选、#105
`GET /api/v1/symbols/location` 单身份定位以及 #106 的结果区/延迟文件打开
/raw role 链路；不改 #109/#105 后端、#103 前缀模式、#107 前缀建议、旧
Full/File path/Exact/Filename prefix/Path prefix 模式或 URL 协议，不做逐键
请求、输入建议、模糊、续页、新后端、跨项目或默认搜索变更。

- **能力门禁**：同时要求 `features.symbol_name_substring_top_k === true`
  （#109 opt-in，默认关闭）与 `features.symbol_location_by_id === true`
  （#105，用于选中项定位）。任一缺失/为 false 时 `#search-mode-symbol-substring`
  （option `value="symbol-substring"`，标签 `Symbol substring`）禁用且隐藏；
  深链接 `?q=...&mode=symbol-substring` 显示显式
  `.symbol-substring-unavailable`（含两个 feature 名与 no-fallback 说明，
  绝不渲染成无命中），对 #109/#105/#103/#107 建议、旧 symbols/search/files
  均零请求，也不替换/降级其它模式。
- **仅显式提交**：只在输入框 Enter 或显式模式提交时请求一次
  `GET /api/v1/symbols/name-substring?snapshot_id=<requestPin>&substring=<literal>`，
  **不带 `limit`/offset/cursor/budget**（使用服务端默认 K=20 与 #109 三态）。
  `substring` 经 `encodeURIComponent` 原样编码一次：不 trim、不折叠大小写、
  不做 Unicode 归一化（NFC/NFD 保持不同），空格/CJK/`+%_*` 均为普通字符；
  空输入不发请求；输入过程中不调度 #107 建议也不发任何候选请求（区别于
  #107）。始终使用已解析的显式 pin；显式提交把捕获的 `requestPin` 写入历史
  `?q=...&mode=symbol-substring&snapshot_id=...`；刷新/Back/Forward 到旧 pin
  时走既有 pinned-unavailable 提示，Enter 零请求且不改写 URL/history。
- **结果与三态**：`.symbol-substring-hit` 原生 button 严格按服务端顺序渲染
  （同名不同 `symbol_id` 单列不合并，`.ln` kind、`.tx`
  `name · lang · scheme · container`、data-symbol-id/snapshot-id/name/scheme/
  kind/lang/container）；无 `limit` 查询框，无 `.search-more`/分页。
  `.meta` 为 `Symbol substring · N symbols` 并在
  `truncated`/`budget_exhausted` 时带对应状态与 pin。
  - `outcome="complete"` 且 entries 非空：正常结果，无提示条；
  - `outcome="complete"` 且 entries 为空：**唯一**的“无匹配”状态，显示
    `.symbol-substring-empty`（`No symbols match this name substring.`）；
  - `outcome="truncated"`：显示 `.symbol-substring-truncated`，明确
    “已知还有匹配”/`showing the first <limit>`、无 Load more/分页；
  - `outcome="budget_exhausted"`：无论 entries 是否为空都显示
    `.symbol-substring-budget`（`role=status`），明确“扫描预算用完，仍可能有
    匹配”、这是 partial result、无自动重扫、无 Load more/分页、不宣称大库
    全量；已返回的 entries 保留渲染。**空 entries 的 `budget_exhausted` 不显示
    `.symbol-substring-empty`，不渲染成“无匹配”/404/complete**。
- **错误区分**：候选请求失败统一显示 `.symbol-substring-error`（
  `data-http-status`/`data-error-code`），与无命中严格分开：400 为
  `Invalid symbol name substring (...)`；409（HTTP 409 或响应 snapshot 不符）
  为 `Snapshot mismatch (...)` + 不回落当前快照提示并沿用标准 Reload；503
  为 `Symbol substring search temporarily unavailable (503 ...)` 明确
  “不是无命中，可稍后重试”；500/其它为通用失败；非法/未知 `outcome` 以 502
  `symbol_substring_invalid` 失败而不显示空结果。任何失败都不回落旧
  `/api/v1/symbols`、#103 前缀或全文/文件搜索。
- **选中定位**：点击或键盘 Enter 明确选择某条 `.symbol-substring-hit` 后，只发
  一次 `GET /api/v1/symbols/location?snapshot_id=<该项 pin>&symbol_id=<该项 id>`
  （同 in-flight 选择去重；pending 期间不写 URL/history、不递增
  `searchRequestSeq`/`viewEpoch`/`detailEpoch`、不查询未选候选）；响应身份/
  pin 必须匹配候选（否则 502 `symbol_location_mismatch`/`symbol_location_invalid`）。
  `located` 复用 #106 的固定 pin `openFile`（`deferViewCommit`/
  `isStillCurrent`）打开返回路径与 1-based 行并在 `#symbol-location-context`
  保留 raw role（`declaration` 不改写）；`no_readable_location` 显示
  `.symbol-location-no-readable`；定位或文件失败（含文件 503）显示
  `.symbol-location-error`/`.symbol-location-file-error`，保留全部候选、搜索
  URL/history 与 pin，重新选择同一项可重试；绝不悄悄切 CURRENT、改同名匹配
  或替换为旧搜索。
- **竞态保护**：候选首屏有独立 `symbolSubstringFirstPage` 身份（requestId/
  epoch/query/pin/placeholder）参与 `isStale()` 并随 viewEpoch/searchMode/
  query/pin 校验；切换模式/Back/新查询后过期响应不会覆盖界面；空草稿切换
  模式会取消 pending 首屏并把 `Searching…` 替换为
  `.symbol-substring-inactive`（明确需要重新显式提交），切回空草稿不会复活
  迟到响应。定位请求复用独立 `symbolLocationRequestSeq`/请求实例清理；延迟
  定位/文件响应在模式切换、Back、新查询或另一候选成功打开后均被丢弃，不
  覆盖当前界面/不抢焦点/不改 URL/history；文件名/目录/文件打开等其它路径
  失效逻辑与 #106 共用，不影响其它模式在途请求。
- **回归**：`xref-nav.spec.ts` 新增 8 项 hermetic（能力双门禁/旧 pin 零请求、
  仅显式提交/一次编码/三态与预算空非无匹配、400/409/503/500/非法 outcome、
  同名选中定位/raw role/no_readable/定位与文件 503 重试、pinned history
  Back/Forward/旧 pin、首屏/定位/文件/Back 受控延迟与空草稿 inactive、原
  #106 显式前缀与 #107 建议回归）；`symbol-substring-real.e2e.ts` 3 项真实
  Git A/B/C + 实际 TCP `xref serve --snapshot --symbol-name-substring` +
  Chromium：三态共享完全相同的 4 个候选身份（A complete 4、B truncated 20
  前 4 相同、C budget_exhausted 4）且 C 上 `late_secret` 空 entries 的
  `budget_exhausted` 用无扫描预算的 #103 前缀路由证明目标符号真实存在；
  同名两 ID 真实跳转/回退、声明 raw role、字面特殊字符/空格/Unicode
  NFC/NFD 一次编码、A/B rename/remove/add 隔离/脏工作树/跨 pin 409/旧 pin
  深链接零请求；默认未启用服务能力关闭/深链接零请求/前缀与建议回归、受控
  延迟的首屏取消/定位/文件过期丢弃与真实文件 503 重试。复现：
  `cd web && npm run test:ui`（新增 8 项通过）、
  `cd web && npm run build && XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts symbol-substring-real.e2e.ts`
  （3 passed）、以及既有 `symbol-prefix-real.e2e.ts` /
  `symbol-prefix-suggestions-real.e2e.ts` 回归。

## 9. `GET /api/v1/refs`

请求：`symbol_id`、`limit`（默认 **100**，服务端上限 1000）、`offset?`、
`cursor?`、`origin?`、`snapshot_id?`。`offset` 与 `cursor` 互斥。

返回：`references[]`（`path`、`kind`、`status`、`relation`、
`target_symbol_id`、`target_rank`、`origins`、`primary_conflict`、
`primary_is_final`、`evidence[]`、`evidence_partial`、`partial_reason`、
`untargeted_origins`、`candidates_truncated`、`confidence`、
`confidence_scope`、0-based UTF-16/字节范围）、`next_offset`、`next_cursor`、
`complete`，以及 `requested_symbol_id`、`evidence_budget_reached`、
`response_bytes`、`partial_reason`。keyset cursor 是不透明字符串，绑定
loaded snapshot、symbol_id 和 origin；过期 snapshot 返回 409，跨
symbol/origin 或损坏返回 400。首屏之后带 `next_cursor` 继续，不再以
OFFSET 丢弃已扫描前缀。默认 origin 视图使用 snapshot-local
`ref_occurrence_keys(symbol_id,path,start,end)` 主键 seek，显式 `origin` 视图
使用 `ref_origin_occurrence_keys(origin,symbol_id,path,start,end)` 主键 seek
（按 `origin + symbol_id` 前缀做有序 keyset；offset 与 cursor 深页都不重新
分组全扫，alias 展开同时查询请求身份与 alias 身份并合并去重）。page work
不再随 target posting 总量线性增长。兼容路径：缺少
`meta.ref_origin_occurrence_keys="1"`/可选表的旧 format-22 快照、可变
Store 以及无 refs/coverage 的未知 origin 走有界 fallback（未知 origin 的
可见性等价于 L1 视图，从已物化的 `'l1'` keyset 服务）；无可见 ref 的原生
origin 返回空。旧快照仍可读，下一次非 no-op `xref index` 会发布一代同时
物化默认与显式 origin postings（不改变 `INDEX_FORMAT`）。既有 `next_offset`
分页保持兼容；旧 `offset` 上限仍适用，cursor 可跨过 10k offset 上限。

页级预算：aggregate ref/target evidence tuples 不超过
`REFS_PAGE_EVIDENCE_BUDGET=4096`；ref rows 不超过
`REFS_PAGE_ROW_BUDGET=8192`；target-row lookup 不超过
`REFS_PAGE_TARGET_ROW_BUDGET=16384`。row/lookup 预算在 materialize 前限制，
因此大量 untargeted ref row 不能靠“几乎不消耗 tuple”绕过。预算阻断分页时
`complete=false`、`evidence_budget_reached=true`、`partial_reason` 非空，并
返回基于最后一个已包含 occurrence 的 `next_cursor`；继续翻页不会重复或丢失
后续 occurrence。如果剩余预算太小，下一 occurrence 会整体 defer 到下一页，
而不是返回无意义的极短 partial。

响应体中的 occurrence JSON 总量不超过 2 MiB，单项超过 256 KiB 时按
evidence → origins → untargeted_origins 的优先级保留有界前缀，并为随后
添加的 flags/reason 预留 4 KiB（避免“裁剪成功但因 flag 反而 413”）。
分别设置 `evidence_partial`、`origins_truncated`、
`untargeted_origins_truncated`；identity/path 不做静默截断。若单项在裁剪后
仍超过 256 KiB，返回非重试 `413 {"code":"response_too_large"}`，而不是接受
超标首项。`evidence_complete` 区分“occurrence 枚举完整”与“evidence 完整”；
`work` 返回本页实际扫描的 `ref_rows`、`target_rows`、`evidence_rows`，作为
可复现的资源代理指标。

如果页面剩余预算不足以完整读取一个 occurrence，但 fresh page 的完整预算
可以读取它，则该 occurrence 整体 defer 到下一页，而不是发布一个由页边界
造成的永久 partial；第一项仍保证进度，单项自身超过整页预算时显式 partial。

一个 reference 按源码字节区间 `(file,start_byte,end_byte)` 聚合，不按原始
symbol 字符串聚合：同一 occurrence 在多个 origin 下可能有不同的 raw symbol
拼写，但仍应作为同一处代码展示。`origins` 是无损、排序后的证据 origin 列表，
origin 字符串本身可以包含逗号。`evidence[]` 保留每个真实
`(origin, raw_target_symbol_id, target_symbol_id, rank, confidence, status,
relation, via_alias)` tuple，包括不指向请求身份的其它 primary；`target_symbol_id`
是应用与点查相同的 per-origin L1→SCIP alias 规则后的身份。

`status` 是该 occurrence 的摘要，由与 point/spans 相同的
`evaluate_overlap_evidence` 纯函数按加载到的 evidence 计算（partial 时只是
observed 值）。scalar `relation` 是
`primary`/`candidate`/`mixed`/`alias_primary`/`alias_candidate`/`alias_mixed`/
`other`；`target_rank` 和 `confidence` 只在选中身份的同一组真实 tuple 一致时
给出，否则为 null，绝不从另一个 target/origin 借用 `exact`。
`primary_conflict=true` 表示规范化并合并 alias 后存在多个 rank-0 resolved
primary。`primary_is_final=false`（同时 `evidence_partial=true` 且
`partial_reason` 非空）表示 occurrence 的证据预算被截断，status/conflict 只是
observed 值；该 occurrence 不应自动导航。每个 occurrence 的 ref 行与 target
tuple 分别有上限（当前 ref 行 1024、target tuple 512），任一上限命中都会显式
partial，绝不返回未标注的完整结论。`untargeted_origins` 列出只有 ref、
没有任何 target 的 origin。`complete=false` 时继续带 `next_cursor`（或旧
`offset`）翻页；不要假定第一页就是全部。

## 9.1 `GET /api/v1/relationships`

库内单跳 SCIP 关系读的 HTTP 桥接，不做图遍历、上下文聚合或推断边。

请求：**必填显式** `snapshot_id`、`symbol_id`、`direction`（`incoming` 或
`outgoing`）、可选 `origin`、可选 `limit`（默认 20，服务端硬上限 100；
`0`/`>100` 返回 `400 bad_request`，不静默 clamp）。缺少/空 `snapshot_id`
返回 `400 bad_request`；不匹配当前 loaded snapshot 返回 `409
snapshot_mismatch`；不存在的 `symbol_id` 返回 `404 not_found`；非法
`direction` 返回 `400 bad_request`。只有当快照缺少显式 `origin` 复合索引
（例如未重建的旧 format-22 generation）且请求带 `origin` 时返回 `409
{"code":"relationship_origin_index_missing"}`，错误正文带所需索引名及
“新输出目录 fresh index build + 用原 origin 重新严格导入 SCIP”的恢复指引；
不会返回空成功，也不会静默回落慢扫描。不带 `origin` 的查询仍可用。

返回（与库 `Searcher::relationships_one_hop` 的 `RelationshipPage` 逐字段一致）：
`snapshot_id`、`symbol_id`、`direction`（`incoming`/`outgoing`）、`origin`
（未过滤为 `null`）、`limit`、`truncated`、`edges[]`。每条 edge 只含存储中
已有证据：`relationship_id`、`origin`、`source_symbol`/`target_symbol`（producer
原始 raw spelling）、`source_symbol_id`/`target_symbol_id`、`source_file_id`、
`source_file`（关系边来源文档路径，缺失为 `null`）以及四个直接来自 SCIP flags
的布尔值 `is_reference`/`is_implementation`/`is_type_definition`/`is_definition`。
空结果是 `200` + `edges:[]`、`truncated:false`；截断是 `truncated:true` 且最多
`limit` 条，按 snapshot 内 relationship id 升序稳定返回。不输出位置/span，
不把边解释为已证明的调用边/动态分派或跨 origin 合并；调用方需结合 flags 与
raw 证据读取。响应 shape 自 #189 起由 `relationships-response.schema.json`
机器描述并与 context `kind=relationships` data 共享；该 route 仅 `.get()`
注册，无显式 HEAD 405 handler，axum 对 HEAD 走同一 GET 语义并去 body；
HEAD 不是 `405 + Allow: GET`。详见 §9.10。

## 9.2 Web 固定快照 SCIP 单跳关系浏览（#129）

**范围（Web-only）**：在现有 point xref 详情中，当存在明确已选稳定 symbol
handle（`resolved` 且 `primary_symbol_id` 对应 target；或 `ambiguous` 中用户
显式点击某个候选后的 target）时，提供显式 `Stored SCIP relationships` 只读
入口；复用 #72 `GET /api/v1/relationships`，不改 backend/schema/MCP/context/
全图/分页/推断/私有源。`ambiguous` 候选列表阶段不猜测首候选、不展示入口、
不发请求；无 target/`unresolved`/primary target unavailable 同样不请求。
外部无位置候选被显式选择后仍展示该 handle 的原始关系证据，不伪造跳转位置。
现有 refs/定义/候选/文件行链接不变。

- **Capability 门禁**：严格 `capabilities.features.relationships === true`；
  缺失/false/加载失败时在明确 handle 的入口位置渲染
  `.xref-relationships-unavailable`（`role=status`，含
  `features.relationships` 与 `no fallback`），不渲染按钮/方向选择、不发
  `/api/v1/relationships` 请求，也不显示成 `.xref-relationships-empty`
  “无关系”。
- **显式方向与请求**：capability 为 true 时入口含说明（标注 raw stored SCIP
  producer evidence，not inferred callers/callees）、方向 `<select>`
  `.xref-relationships-direction`（`outgoing`/`incoming`，默认 `outgoing`，
  只读状态不自动提交）与显式按钮 `.xref-relationships-open`（带
  `data-symbol-id`）。改变方向不自动请求；每次显式点击捕获当前固定
  `snapshotId`、当前文件路径、`detailEpoch`、精确 `symbol_id` 与方向，只请求
  `GET /api/v1/relationships?snapshot_id=<pin>&symbol_id=<id>&direction=<dir>`
  （两方向/三参数各 `encodeURIComponent` 一次；不发送 `origin`/`limit`/其他
  参数，使用服务端默认 limit=20；不提供复杂 origin 选择器）。动作不写 URL 或
  历史栈。响应校验 `snapshot_id`、`symbol_id`、`direction`、`origin`
  （string/null）、`limit`、`truncated`、`edges[]` 各字段类型与四 flags；200
  响应 snapshot 不符按 `SnapshotError(409, 'snapshot_mismatch')` 呈现，不回落
  CURRENT。
- **展示（只读原始证据）**：结果面板 `.xref-relationships-panel` 位于 `#xref`
  当前详情下方，含标题（方向）、Close（`.xref-relationships-close`）、原始
  producer 证据说明与固定 pin/symbol/direction/limit meta。成功按 API 原序渲染
  `.xref-relationships-edge`（`data-relationship-id`/`data-origin`/
  `data-source-symbol-id`/`data-target-symbol-id`/`data-source-file`/四 flags
  data 属性）：origin、raw `source_symbol`/`target_symbol` 原文（`textContent`
  普通文本）、`relationship_id`、`source_file_id`、可为 `null` 的
  `source_file`（字面 `source_file: null`）及四个 SCIP flags
  `is_reference`/`is_implementation`/`is_type_definition`/`is_definition` 的
  true/false；边是不可点击的展示行，不提供选中跳转/位置伪造/排序重排/
  callers/callees 推断。`truncated=true` 显示 `.xref-relationships-truncated`
  （已知还有更多、展示前 `limit` 条、无总数推断、无 Load more/分页/自动请求）；
  `edges.length===0 && !truncated` 显示 `.xref-relationships-empty` 成功态，
  与截断/不可用/错误明确区分。
- **错误与重试**：`.xref-relationships-error`（`role=alert`，
  `data-error-code`/`data-http-status`）区分：
  - 409 `snapshot_mismatch`（`.xref-relationships-snapshot-mismatch`，明确
    “No fallback to the current snapshot was performed” 与捕获 pin）；
  - 404 `not_found`（`.xref-relationships-not-found`，`Unknown symbol handle`）；
  - 400（非法/空 direction、limit 0/101 等由服务端 typed 拒绝，不在 UI clamp）、
    500/网络/响应格式错误（明确失败且无 fake empty/success data）；
  - 旧 format-22 缺复合 origin 索引的 #72 行为保持不变（本入口不发送 origin，
    后端 typed 错误若返回原样呈现）。
  失败面板提供 `.xref-relationships-retry`，用同一捕获 pin/symbol/direction
  重发全新请求；不自动重试/不回落 CURRENT。旧 pinned URL 仍走既有
  `.snapshot-unavailable`，零关系请求且不改写 URL。
- **异步 ownership**：独立 `relationshipsToken` + `relationshipsPanel` 捕获
  token/snapshot/symbol/direction/`viewEpoch`/`detailEpoch`/file path/DOM
  connected 校验；不递增/不改变共享 `viewEpoch`/`searchRequestSeq`/
  `detailEpoch` 既有语义。`showXref`/`renderXref`/`renderLocationHead`/
  `renderDefinitionChoices`/`loadRefs`/`clearXref`/`applyUrlState`、打开目录历史/
  descendant/file history/blame/diff/include 等 xref/refs 详情或面板替换时主动
  失效 token/panel；被丢弃的旧成功/失败响应清理局部状态并直接丢弃，不复活旧
  面板/不覆盖当前详情/不产生死按钮。重复显式点击或切方向提交递增 token 替换
  面板；Close 仅对当前 token 生效，移除面板并回焦入口，保留现有详情/refs；
  切文件/Back/Forward/点击 ref 或 location 后旧响应不复活。
- **测试与复现**：
  - `web/tests/xref-nav.spec.ts` 9 项 hermetic（当前全量 `npm run test:ui`
    **266 passed**）：capability 关闭明确 unavailable 零请求；旧 pinned URL
    零请求；显式入口/两方向请求/重复点击新鲜 token/截断 vs 空结果/显式
    direction 提交/关闭回焦/URL 与历史不变/边不跳转；404/409/500/200 错 pin
    响应与同 pin 重试；ambiguous 不猜候选、显式选择外部候选后精确 handle
    请求；same-file 换符号/Close/Back/Forward/ref 导航/location head 重渲染旧
    响应不复活。
  - `web/tests/xref-relationships-real.e2e.ts` 3 项真实 Git A/B + 两 origin
    SCIP + 实际 TCP `xref serve` + Chromium（`playwright.real.config.ts`）：
    固定 pin 的 20 条截断结果/两 origin 顺序/raw source+target/四 flags/
    nullable `source_file` 与直接 HTTP oracle 逐项对拍；incoming Source 空成功
    vs Target 两 origin 非截断；重复显式请求与关闭焦点；B pin 对拍与旧 A pin
    URL 零请求；404/409/500 错误区分与同 pin/symbol/direction 重试回真实 TCP
    服务；pending 切符号后旧响应不复活且新显式请求可用。
  - 三种部署 base：`cd web && npm run test:build-base`；真实 e2e：
    `npm run build` 后
    `XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts xref-relationships-real.e2e.ts`。

## 9.3 Web 固定快照引用源码预览（#130）

**范围（Web-only）**：在现有 point xref 的每条 references 行旁增加显式
`Preview` 按钮（`.xref-ref-preview-open`，与 `.xref-ref` 为兄弟原生
`<button>`，不嵌套 button，键盘可达），不离开当前阅读位置即可查看该条引用的
少量固定快照原文。复用既有 `GET /api/v1/file`，不新增 schema/backend/MCP/
context/自动预取/批量 snippet/通用缓存/关系边跳转/#130 本身不包含定义或位置
预览（#134 的定义/位置源码预览见 9.4）；不读取 live 工作树、CURRENT、其他同名
候选。

- **捕获与请求**：按钮及面板携带固定 pin、引用 `path`、0-based
  `start_line`/`start_character`（UTF-16）和 occurrence identity
  （`data-occurrence-key` 与既有 refs 去重键一致：优先 `path+start_byte+end_byte`，
  否则 `path+start_line+start_character+end_line+end_character`）。仅显式
  Preview 动作请求一次 `GET /api/v1/file?path=<path>&start_line=<start>&end_line=<end>&snapshot_id=<pin>`，
  窗口为 `[max(0, ref.start_line - 2), ref.start_line + 3)`（最多 5 行），
  `path`/`snapshot_id` 各 `encodeURIComponent` 一次；不携带 char/col/limit/
  其他参数。服务端按 EOF 截取后的实际 `start_line`/`end_line`/`lines` 必须
  与请求窗口一致；动作不写 URL/history、不改变主编辑器。
- **展示**：`.xref-ref-preview-panel` 位于 `#xref` 当前详情下方，每次只有一个
  preview，替换旧 preview。逐行显示服务端真实行号（`.xref-ref-preview-line-no`，
  1-based 展示）与原文文本（`textContent` 纯文本，保留空白/tab/CRLF 字符与
  HTML-like 文本），引用开始行加 `.xref-ref-preview-start` 与
  `reference start` 标识；不编造列或位置。成功结果最多显示 8 KiB UTF-8
  源文本（`MAX_REF_PREVIEW_BYTES=8192`，按 Unicode code point 安全截断，不拆
  UTF-8 字符）。显示预算**先保留引用开始行**（引用行自身超长时也保留真实行号
  与 marker，仅显示部分源文本并加 `.xref-ref-preview-line-partial` /
  `line truncated` 标记），剩余预算按距引用行由近及远分配上下文（引用前/后
  邻近行），最终总按真实行号升序排列；因此引用前超长行不会把引用行挤出显示。
  部分行带 `.xref-ref-preview-line-partial` 与
  `.xref-ref-preview-line-partial-marker`；未显示的上下文行带
  `.xref-ref-preview-omitted` 列出真实行号；`.xref-ref-preview-truncated`
  明确标记仅为部分显示且该上限不是网络响应字节上限；`meta` 的
  `displayed lines ...` 只声称实际渲染出的行号范围（压缩 ranges），不声称全文。
- **响应校验与错误**：200 响应校验 `snapshot_id`、`path`、`start_line`/
  `end_line`/`lines` 形状与长度；200 错 pin 按 `SnapshotError(409,
  'snapshot_mismatch')` 处理，明确 no fallback 与请求 pin；窗口不含引用开始行
  显示 `.xref-ref-preview-out-of-range` (`data-error-code="out_of_range"`)
  而不是空成功。`.xref-ref-preview-error` (`role=alert`,
  `data-error-code`/`data-http-status`) 区分：409 snapshot mismatch
  (`.xref-ref-preview-snapshot-mismatch`，明确 no fallback 与请求 pin)、
  404 不可用文件 (`.xref-ref-preview-not-found`)、400 不可用/越界区间
  (`.xref-ref-preview-unavailable`)、500/网络/响应格式错误；失败面板提供
  `.xref-ref-preview-retry` 用同一捕获 pin/row 重发，不自动重试、不回落
  CURRENT、不把错误显示成空结果。
- **异步 ownership**：独立 `refPreviewToken`/`refPreviewPanel` 捕获
  token/snapshot/path/line/character/occurrence/viewEpoch/detailEpoch/contextPath/
  refsBox/panel connected 校验，不改变共享 `viewEpoch`/`searchRequestSeq`/
  `detailEpoch` 语义。A row pending→B row、同一 row 重复点击、Close、切符号、
  refs Load more、文件/ref 导航、Back/Forward、打开关系/file history/blame/diff/
  include 等右侧面板或详情替换时递增/失效旧 token 并移除旧 panel；丢弃的旧
  成功/失败响应不覆盖、不复活、不留下死按钮。Close 仅对当前 token 生效并回焦
  仍连接的 Preview 入口，焦点已移到别处时不偷焦点。保留 refs 列表原始顺序、
  深分页和 #64/#129/#101/#122 行为；关闭历史等替换右侧详情的面板后，重新显式
  打开 point xref 的 Preview 仍可用。
- **测试与复现**：
  - `web/tests/xref-nav.spec.ts` 7 项 hermetic（全量 `npm run test:ui`
    **273 passed**）：显式按键 5 行窗口（普通 5 行不截断）、纯文本/空白/行号/
    开始行标记/occurrence/一次编码/URL-history-编辑器不变；首行窗口/CRLF/
    8 KiB UTF-8 安全截断；引用行自身超长保留行号+marker+部分文本与 omitted；
    引用前超长行不得挤掉引用行（保留邻近上下文、超长行局部标记、omitted 明确
    列出）与引用后超长行；错 pin 200、404/400/500/超界位置错误区分与同 row
    重试；row A→B、同 row 重复、Close 回焦、Load more、关系面板、Back/Forward
    的 pending ownership；文件历史与 blame 面板替换下旧响应不复活及重新打开；
    符号切换/原 ref 导航旧响应丢弃且 Preview 仍可用。
  - `web/tests/xref-ref-preview-real.e2e.ts` 3 项真实 Git A/B + dirty 工作树 +
    实际 TCP `xref serve --snapshot` + Chromium（`playwright.real.config.ts`）：
    固定 A pin 的首行/EOF 末行/CRLF+空格/CJK/emoji/HTML-like 文本/超长行在引用
    前、引用行自身与引用后三种截断，均与 HTTP oracle 和 `git show` blob 逐项
    对拍并核对真实行号/marker/局部/omitted/meta/8 KiB 上限；路径含空格、`+`、
    `%`、CJK 仅编码一次；>200 refs 的 Load more 保持原始行序并预览第二页；原
    `.xref-ref` 点击仍导航；B pin 与 dirty/CURRENT 隔离；200 错代、真实
    TCP 409 错 pin、真实 TCP 404（路径改写）、500 和超界窗口均明确报错并同
    pin/row 重试成功；旧 pin URL 零请求；真实 pending 跨 row/同 row/Close
    回焦/关系面板/文件历史/Load more ownership。
  - 三种部署 base：`cd web && npm run test:build-base`；真实 e2e：`npm run build`
    后 `XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts xref-ref-preview-real.e2e.ts`。

## 9.4 Web 固定快照定义源码预览（#134）

**范围（Web-only）**：在现有 point xref 已明确选中的 symbol 的具体
definition/declaration/location 行旁增加独立、键盘可达的原生
`<button>` `Preview`（`.xref-location-preview-open`，与 `.xref-loc` /
`.xref-target` 为兄弟节点，不改变原点击或选择/跳转行为），覆盖当前
location head、`All locations` 其它具体 location、多个 definitions 的显式
候选行，以及 resolved 的单一 definition/declaration 行。没有可读位置的
external/unknown/ambiguous 未选 target 不渲染 Preview、不发请求、不猜第一
候选、不把声明冒充定义；既有 resolved 自动导航行为不变。复用 #130 的小范围
请求/渲染函数、8 KiB 显示预算和单一 preview 面板；不新增 schema/backend/MCP/
新导航流程/通用缓存/预取。

- **捕获与请求**：按钮、面板和结果携带捕获的固定 pin、`symbol_id`、`path`、
  真实 `role`、0-based UTF-16 `start_line`/`start_character`/`end_line`/
  `end_character` 与 location identity（`data-symbol-id`、
  `data-location-path`、`data-location-start-line`/`-start-character`/
  `-end-line`/`-end-character`、`data-location-role`、`data-location-key`）。
  仅显式 Preview 动作请求一次既有
  `GET /api/v1/file?path=<path>&start_line=<start>&end_line=<end>&snapshot_id=<pin>`，
  窗口为 `[max(0, location.start_line - 2), location.start_line + 3)`（最多
  5 行，EOF 截取），`path`/`snapshot_id` 各 `encodeURIComponent` 一次；
  不携带 char/col/limit 等参数。动作不写 URL/history、不移动主编辑器、不
  重置或重排 refs、不直接跳转；原 location/ref 按钮仍可用。未点击时零
  `/api/v1/file` 预取请求。
- **展示与角色**：`.xref-location-preview-panel`（同时带共享
  `.xref-source-preview-panel`）位于 `#xref` 当前详情下方，内部为
  `.xref-location-preview-*`；每次只有一个源码 preview，定义 preview 与
  #130 引用 preview 通过共享 `refPreviewPanel`/`refPreviewToken` 双向互斥。
  逐行显示真实行号（1-based 展示）与原文纯文本（保留空白/tab/CRLF 字符与
  HTML-like 文本），location 开始行带 `.xref-location-preview-start` 及
  `${role} start`（`definition`/`declaration` 原样），meta 明确显示
  `${role} start line ... · symbol ...`；复用 #130 的 8 KiB UTF-8 安全截断：
  先保留 location 开始行，剩余预算按前 1、后 1、前 2、后 2 分配上下文并按
  真实行号升序；超长行/上下文分别带 partial、`line truncated`、omitted
  真实行号、truncated 说明，meta `displayed lines` 只写实际渲染 ranges。
- **响应校验与错误**：校验 `snapshot_id`、`path`、窗口形状/长度与是否包含
  location 开始行；200 错 pin 按 `SnapshotError(409, 'snapshot_mismatch')`
  明确 no fallback 并显示请求 pin；200 错 `path`、窗口不含开始行
  （`.xref-location-preview-out-of-range`，`out_of_range`）、404
  (`.xref-location-preview-not-found`)、400
  (`.xref-location-preview-unavailable`)、500/网络/格式错误均以
  `.xref-location-preview-error`（`role=alert`、`data-error-code`/
  `data-http-status`）区分，不显示空成功；`.xref-location-preview-retry`
  使用完全相同捕获的 pin/location/window 重发，不自动重试、不回落
  CURRENT/live 工作树。
- **异步 ownership 与焦点**：共享 token/state 捕获
  snapshot/symbol/role/path/start/end/key/viewEpoch/detailEpoch/contextPath/
  anchor/entry/panel connected；不改变既有共享 `viewEpoch`/
  `searchRequestSeq`/`detailEpoch` 语义。旧 HTTP 200 迟到时，跨不同具体
  location、定义→引用、引用→定义、Close、切 symbol、文件/ref 导航、
  Back/Forward、关系/file history/blame/diff 等面板替换、refs Load more
  均丢弃旧成功/失败响应，不覆盖、不复活、不留死按钮；Close 仅对当前 token
  生效并回焦仍连接的 Preview 入口，焦点已移到别处时不偷焦点。保留 #130 引用
  preview、#129 关系面板、#64 固定行链接、既有引用顺序/分页/关系证据。
- **测试与复现**：
  - `web/tests/xref-nav.spec.ts` 新增 10 项 hermetic（全量
    `npm run test:ui` **283 passed**）：显式按键精确 pin/窗口/一次编码/角色与
    0-based UTF-16 范围 identity/真实行号/marker/纯文本/无预取与 URL-history-
    编辑器-refs 不变；EOF clamp、CRLF/CJK/emoji/HTML-like 与 declaration
    角色不冒充 definition；超长行位于 location 前/自身/后时的预算优先、
    partial/omitted/真实 displayed lines；多 definitions 显式候选不隐式选择、
    原候选仍导航；ambiguous 未选 target、external、declaration-only、多定义
    角色与零请求；wrong pin/200 wrong path/404/400/500/out-of-range 错误区分
    与同捕获 pin/location 重试；跨 location、定义↔引用互斥、Close 回焦/不偷
    焦点、切 symbol、关系/history/文件/Back/Forward pending 丢弃。
  - `web/tests/xref-definition-preview-real.e2e.ts` 3 项真实 Git A/B + dirty
    工作树 + 真实 TCP `xref serve --snapshot` + Chromium（含真实 `xref
    import-scip` 生成同 symbol 两 definition 与无位置 external 引用）：
    definition/declaration 角色与范围 identity、真实原文/行号/marker 与 HTTP
    oracle 和 `git show` blob 逐项对拍；首行/EOF 末行、CRLF+空格/CJK/emoji、
    含空格/`+`/`%`/CJK 路径一次编码；超长行前/自身/后 8 KiB 截断与 blob
    前缀对拍；同名不同文件 location、显式多定义候选选择、declaration-only、
    external 零请求、A/B 与 dirty/CURRENT 隔离；refs 205 条首页/Load more 顺序
    和面板行为保持；真实 409 错 pin/404/路径改写 200 错 path/500/400/超界窗口
    错误后同 pin/location 重试成功；真实 HTTP 200 先完成再延迟交付的 pending
    跨 location、定义↔引用、Close 回焦、关系/文件历史面板、symbol 切换与
    Back/Forward ownership。
  - 三种部署 base：`cd web && npm run test:build-base`；真实 e2e：`npm run build`
    后 `XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts xref-definition-preview-real.e2e.ts`。

## 9.5 Web 固定快照引用显式 origin 筛选（#136）

**范围（Web-only）**：在现有明确选中的 symbol 的 references 面板增加显式
origin 选择与 Apply 动作，把筛选交给既有 `GET /api/v1/refs` 服务端分页，
不对已加载的 200 条做本地假筛选；不新增 backend/schema/MCP、kind/path/
confidence 筛选、跨项目或语义推断。原默认合并视图、初始请求和初始入口保持
不变，不自动预取任何 origin。

- **已知 origin 元数据**：bootstrap 读取同 pin 的 `GET /api/v1/stats` 时
  捕获 `coverage.by_origin[].origin`（忽略非字符串/空串，按精确字符串去重），
  并与 stats 的 `snapshot_id` 绑定；选项还包含服务端既有基线 origin `l1`。
  只在当前固定 snapshot 的捕获匹配时使用该元数据；无 coverage 元数据时仅
  展示 Default 与基线 `l1`，不读取 live/CURRENT、不猜测 unknown producer，
  也不把后端 unknown origin 的 L1 fallback 冒充为该 origin。界面明确显示
  “stats coverage + baseline l1、不声称覆盖所有 producer”的说明。选项文本
  以 `textContent` 渲染，value 为精确 origin 字符串（Default 为空值）。
  选择下拉选项只是待应用状态，不发请求也不改变当前筛选标签。
- **显式 Apply 与请求**：只有显式点击 `.xref-refs-origin-apply` 才切换筛选；
  目标 origin 必须在该固定快照的已知选项内，否则本地 typed `unknown_origin`
  错误，零请求、保持当前筛选且不回落默认。Apply 后立即清空旧列表/旧
  Load more/旧 preview，重置 offset/cursor/cursorMode/consumedCursors/
  seenOccurrences/shown/计数，随后发送一次
  `GET /api/v1/refs?symbol_id=<id>&limit=200&offset=0[&origin=<origin>]&snapshot_id=<pin>`；
  `origin`/`snapshot_id` 各 `encodeURIComponent` 一次（含空格、`+`、`%`、
  Unicode 的 origin 原样保留），不发送 cursor；Default 不带 `origin`。
  动作不写 URL/history、不移动主编辑器、不影响文件内容。续页只带捕获的
  同一 pin+symbol+origin 与上一页 `next_cursor`（或兼容旧 `next_offset`），
  不串用旧 origin 的 cursor/offset；切回 Default 重新请求独立默认首屏，不复用
  缓存或旧筛选状态。`GET /api/v1/refs` 的响应契约/服务端 origin 绑定的
  cursor 校验（跨 origin 400、错 pin 409、旧 format-22 origin postings
  fallback）沿用 §9，不改后端。
- **展示与状态**：`.xref-refs-filter` 内提供
  `.xref-refs-origin-select`、`.xref-refs-origin-apply`、
  `.xref-refs-origin-note` 与 `role=status` 的
  `.xref-refs-filter-current`；`.xref-refs` 及当前标签以
  `data-filter-mode="default|origin"`、`data-filter-origin` 和
  `data-symbol-id`/`data-snapshot-id` 标明身份。旧 origin 结果不会在新
  origin 标签下出现。行顺序、occurrence 去重、`.xref-ref` 点击/跳转、
  `.xref-ref-preview-open` 预览和 `.xref-relationships-panel` 关系面板保持；
  局部 `evidence_partial`/`origins_truncated`/`untargeted_origins_truncated`
  继续用 `.xref-ref-partial` 标明，页面级
  `evidence_budget_reached`/`evidence_complete=false`/非空 `partial_reason`
  用 `.xref-refs-partial-note` 标为 Partial evidence（只是当前页/当前证据
  结论，不冒充完整结果）。`complete=false` 时提供
  `.xref-refs-more`（`aria-disabled`/`aria-busy` 防止重复点击，保留可聚焦）
  或 limit 说明；`complete=true` 且无可见引用时，显式 origin 显示
  `.xref-refs-empty` 完整空结果（明确 no fallback to the default view），
  不完整空页显示 `.xref-refs-partial-empty`，与默认既有空结果文案区分。
  Continue 校验沿用既有 cursor 循环/缺 cursor/offset 不前进/重复 occurrence
  拒绝且不追加、不自动重试。
- **错误、ownership 与焦点**：`.xref-refs-error`（`role=alert`，
  `data-http-status`/`data-error-code`/`data-error-kind`/`data-filter-*`）
  区分 400 `bad_request`（`References request rejected`）、409 snapshot
  mismatch（`Snapshot mismatch`，仍同时触发全局限定 reload 提示但不改当前
  origin/不回落）、503 `busy`（`References service busy`，仅手动重试，不自动
  退避重试）、500 `server_error`（`Loading references failed`）及网络/格式
  错误。`.xref-refs-retry` 用完全相同的捕获请求（symbol/pin/origin/offset/
  cursor）重发；不偷偷改回 Default，也不留下旧结果却标新 origin。独立
  per-panel generation/active view 捕获 symbol/pin/viewEpoch/detailEpoch/
  box connected：加载中切 A→B→Default、任意中途切换、旧 200 或旧错误迟到
  （包括已取得的真实 HTTP 200/409 延迟交付）均不覆盖新列表/标题/标签、不
  复活旧 Load more/preview、不留死按钮；切 symbol/文件、原 ref 导航、
  Back/Forward 同样丢弃旧响应。Apply 后焦点留在仍连接的 Apply；Retry 清掉
  错误前把焦点交接给仍连接的 Apply；Load more 在旧入口仍聚焦时成功交接给
  重建的 Load more 或终端 Apply，焦点已移到别处时不偷焦点；切换 origin 时
  若旧 preview 内有焦点则回焦 Apply。
- **测试与复现**：
  - `web/tests/xref-nav.spec.ts` 新增 9 项 hermetic（当前全量
    `npm run test:ui` **292 passed**）：同 pin stats coverage + baseline l1
    去重选项/默认请求不变/无预取/选择不请求/Apply 单次精确一次编码含空格
    `+%` Unicode origin/URL-history-编辑器不变；无 coverage 元数据仅
    Default+l1、篡改 unknown origin 零请求无 L1 fallback、基线 l1 可用；
    400/409/503/500 区分与同捕获请求重试、不回落/不自动重试、完整空 origin
    结果；A/B 切换重置 cursor/offset/seenOccurrence/计数、相同不透明 cursor
    可跨 origin 重用、续页同 pin+symbol+origin、切回 Default 独立首屏；
    incomplete empty vs 完整空、页面级 partial note 与行 partial；explicit
    origin 重复 occurrence 拒绝；A/B/Default 延迟 200/错误、旧 Load more/
    preview 不复活且关系面板保留；聚焦 Apply/Retry/Load more 交接与移动焦点
    不被偷；pending 响应在 symbol 切换与重访后丢弃。
  - `web/tests/xref-refs-origin-real.e2e.ts` 4 项真实 Git A/B + dirty 工作树 +
    两 origin 真实 SCIP（含空格/`+`/`%`/Unicode origin、同 symbol 差异引用、
    3 处双 origin 重叠 occurrence、>200 首页+continuation、512 target 行
    evidence budget 真实 partial）＋真实 TCP `xref serve --snapshot` +
    Chromium（`playwright.real.config.ts`）：固定 gen A 下 default 与 stats
    coverage+基线 l1 的每个已知 origin 逐页对比真实 HTTP `/api/v1/refs` 全部
    rows/顺序/0-based UTF-16 范围/occurrence key/证据 origins/partial marker/
    partial note，验证默认 223、origin A 211、origin B 18、l1 223 及重叠/差异
    引用、origin 精确一次编码、续页固定 pin/symbol/origin、切回 Default 独立
    首屏、原 ref 点击与原预览保持且不读 dirty worktree；gen B 固定 pin/dirty
    隔离、真实 409 wrong pin、真实 400 跨 origin cursor 拒绝（同 origin
    cursor 200 正控）、旧 pin 零请求，以及去掉
    `ref_origin_occurrence_keys` table/marker 的旧 format-22 索引对真实 HTTP/UI
    默认与显式 origin 逐字段等价；真实 HTTP 200/409 已取得再延迟交付下
    A→B→Default、旧 Load more/preview 不覆盖/不复活；真实 409 后同捕获
    request 重试成功、Load more、再次切换、切文件、切 symbol、Back/Forward 与
    焦点交接。
  - 三种部署 base：`cd web && npm run test:build-base`；真实 e2e：`npm run build`
    后 `XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts xref-refs-origin-real.e2e.ts`。

## 9.6 Web 引用逐行证据来源与 L1 fallback 可见性（#139）

**范围（Web-only）**：只消费既有 `GET /api/v1/refs` 响应中每行的
`origins`、`evidence[].origin`、`evidence_partial`、`origins_truncated`、
`primary_is_final`、`primary_conflict`、`untargeted_origins` 等字段，
在每条 refs 行内显示实际来源与证据不完整状态；不新增 backend/schema/MCP、
不发额外查询（展开/收起/筛选/预览均不增加 refs 请求或其它网络流量），
也不改 §9.5 的 origin 选择器/分页契约。

- **来源读取与状态**：每行由响应字段直接计算，**绝不从当前筛选的 origin
  推断该行来自它**（例如筛选 A 时响应 `origins: ["B"]` 显示 B；默认 merged
  视图同样显示实际来源，重叠 occurrence 并列显示所有已声明 producer）。
  已知来源始终取 `origins[]` 合法非空字符串项与 `evidence[].origin` 显式
  producer 的**并集**（保持 `origins[]` 顺序，再补其未列出的 evidence origin）：
  非空 `origins[]` 不会隐藏 `evidence[]` 中的 producer；缺失/空 `origins[]`
  时仍从 `evidence[]` 取已知来源并标记 `origins[] missing/empty`；两者均
  缺失/空则显示 `Origins: unknown (response field missing or empty; not exhaustive)`
  （含畸形项时显示 `missing, empty or malformed`），不虚构 `l1` 或任意
  producer。数组中的非字符串/空字符串项与缺少合法非空 `origin` 的
  evidence 条目不被当作 producer，但计入 malformed 并在
  `.xref-ref-origin-partial`/证据区明确标记（`origins[] malformed entries`、
  `evidence[] malformed entries`）；非截断 `origins[]` 未列出的 evidence
  origin 标明不一致（`evidence origin(s) not listed in origins[]`）。上述
  malformed/不一致、`origins[]`/`evidence[]` 缺失/空与以下任一 true/false
  显式不完整旗标均视为 evidence incomplete：`evidence_partial=true`、
  `origins_truncated=true`、`untargeted_origins_truncated=true`、
  `primary_is_final=false`；显示 `.xref-ref-origin-partial`（列出原因）并
  明确已知来源可能不是完整清单。服务端省略的可选 false 截断字段
  （缺失即按非截断处理，不强制字段存在）不会把完整行误判为 incomplete。
- **L1 fallback 判定**：仅当当前显式筛选非 `l1` 且响应已知来源恰好为
  `["l1"]` 时显示 `.xref-ref-origin-fallback`：证据完整时文本为
  `L1 fallback · only l1 evidence (requested origin: <origin>)`
  （`data-fallback-kind="only-l1"`，明确区别于所请求 producer 的证据）；
  证据不完整（如 `origins_truncated=true`、`evidence_partial=true`、
  `primary_is_final=false`、`evidence[]` 缺失、数组混入非法项或 evidence
  含非法 origin 等）时文本为
  `L1 fallback · known l1, full origin evidence unknown`
  （`data-fallback-kind="partial"`），**不声称只有 L1**。已知来源只要含
  任一非 `l1` producer（包括仅由 `evidence[]` 补入却未列于 `origins[]`
  的 producer）就绝不显示 only-l1 或任何 fallback，而显示完整并集与
  `known_partial`/不一致提示。默认 merged 视图和显式筛选 `l1` 的
  `["l1"]` 行是正常基线来源，不标 fallback；证据不完整时只标 partial，
  不标 fallback。
- **展示与安全**：`.xref-ref-row` 内保留原 `.xref-ref` 按钮（loc/kind/
  status/confidence/`xref-ref-partial`）与兄弟 `.xref-ref-preview-open`，
  新增 `.xref-ref-row-main` 与行内紧凑 `.xref-ref-origin-block`
  （`data-origin-state` ∈ `known|known_partial|l1_fallback_only|
  l1_fallback_partial|unknown`、`data-filter-origin`）：
  `.xref-ref-origin-chip`（每个已知 origin 原文，含空格/`+`/`%`/Unicode 原样）、
  `.xref-ref-origin-unknown`、`.xref-ref-origin-fallback`、
  `.xref-ref-origin-partial`。每条行内提供原生可聚焦 `<details
  class="xref-ref-evidence">`/`<summary>Evidence</summary>` 展开
  `.xref-ref-evidence-body`：已知 origins、`evidence[]` 条目数或
  `unknown (missing/empty/malformed)`、畸形计数
  `malformed entries: origins[]=N · evidence[]=M`、evidence origin 未列于
  `origins[]` 的不一致提示、每个 evidence 条目的 origin/relation/status/
  confidence/confidence_scope/target/raw target/rank/via_alias（缺失字段
  显示 `unknown`，非对象畸形条目显示 `evidence entry unknown/malformed`，
  对象条目缺少合法非空 origin 时在 origin 后标 `(malformed)`）、
  untargeted origins 及截断说明、flags（`evidence_partial`/
  `origins_truncated`/`untargeted_origins_truncated`/`primary_is_final`/
  `primary_conflict`/`candidates_truncated`，缺失为 `unknown`）、
  `partial_reason`。所有 producer 名、字段值、源码/文本都经 `textContent`
  纯文本渲染，不作为 HTML/命令执行；不做通用图/新筛选器。
- **既有行为保持**：不改变 refs 顺序/去重/深分页/Load more、原 `.xref-ref`
  点击导航、Preview 源码预览、#129 关系面板、#136 origin 筛选/错误重试/
  迟到响应 ownership；展开证据不写 URL/history、不改主编辑器、不移动焦点；
  共享 `viewEpoch`/`searchRequestSeq`/`detailEpoch` 只读比对不递增。
  #136 的后端响应 `origins`/`evidence` 截断场景沿用真实 partial fixture，
  缺失/空/畸形字段由受控 hermetic mock 覆盖。
- **测试与复现**：
  - `web/tests/xref-nav.spec.ts` 新增 5 项 hermetic（当前全量
    `npm run test:ui` **297 passed**）：默认 merged 显示响应实际 producers/
    重叠出处/expandable raw evidence/`textContent` 安全（含 HTML-like origin）
    且展开零请求、URL-history-编辑器不变；显式 A 下只有 l1 标
    `only l1 evidence`，`origins_truncated`/`evidence_partial`/
    `primary_is_final=false`/`evidence[]` 缺失标 `known l1, full origin
    evidence unknown`（不出现 only l1），filter A 响应 origin B 显示 B，
    mixed 出处不标 fallback，筛选 l1 不标 fallback；缺失/空/畸形字段显示
    unknown 不虚构、evidence-only/origins-only 部分数据提示、malformed
    evidence 文本安全；**negative controls** 覆盖 `origins:["l1", null]`
    混入非法项不标 only-l1、`evidence[]` 含非对象/非法 origin（null/空串）
    计数并标 known l1/full unknown、非截断 `origins:["l1"]` + evidence A
    并集显示 `l1`+A 且绝不标 fallback、`origins:["B"]` + evidence C 并集
    保留 direct 顺序后补 C、仅畸形 `origins[]` 不误判为 missing/empty 且仍
    并集 evidence origin；正控省略可选 false 截断字段的完整 l1 仍为 only-l1；
    continuation 切 B 后迟到 A/L1 响应不串来源，预览/关系面板并存，展开证据
    零网络、URL-history-编辑器不变、原 ref 导航保持。
  - `web/tests/xref-refs-origin-real.e2e.ts`（现共 **5 passed**，含 #136 4 项
    + #139 新增 1 项）真实 Git A/B + 两 origin SCIP + 真实 TCP `xref serve
    --snapshot` + Chromium：default 完整 223 行、显式 A 211 行、B 18 行、
    l1 223 行逐行对拍真实 HTTP 响应 `origins`/`evidence`/partial 状态与
    occurrence 顺序/范围；真实未覆盖文件 L1 fallback、双 origin 重叠、
    evidence budget partial 均显示正确；特殊空格/`+`/`%`/Unicode origin
    原样安全文本；展开证据/预览不增加 refs 请求或其它网络流量；原 ref 导航与
    固定 pin 保持；与 #130/#134/#129 真实回归联跑 14 passed。
  - 三种部署 base：`cd web && npm run test:build-base`；真实 e2e：`npm run build`
    后 `XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts xref-refs-origin-real.e2e.ts`。

## 9.7 xref-index 库层：引用按精确文件路径筛选（#141）

**范围**：仅在 `xref_index::store::Store` 库层新增功能，无 HTTP/Web/MCP
新入口、无 schema/格式升级、无全局索引重建；既有未加 path 过滤的库方法/
行为不变。

- **API**：
  - `Store::refs_for_symbol_page_with_exact_path(snapshot_id, symbol_id,
    limit, offset, origin, path) -> Result<RefPathPage, RefPathQueryError>`
  - `Store::refs_for_symbol_page_after_with_exact_path(snapshot_id, symbol_id,
    limit, origin, path, &RefPathCursor) -> Result<RefPathPage, RefPathQueryError>`
  - 导出 `RefPathCursor`/`RefPathPage`/`RefPathQueryError`。`path` 是单个
    精确、规范化的索引内相对路径（非空、≤4096 字节、正斜杠分隔、无
    control/`\`/`:`、无绝对路径/`.`/`..`/空段）；不做 glob、前缀/子串、大小写、
    Unicode NFC/NFD 或 `%`/`+`/空格归一化，只接受单个 path。无其它筛选维度。
- **索引复用与证明**：默认 merged 复用 `ref_occurrence_keys` 的
  `(symbol_id, path, start_byte, end_byte)` 主键 seek；显式 origin（含未知
  origin 映射 `l1`、L1 fallback、alias 双 posting）复用
  `ref_origin_occurrence_keys` 的 `(origin, symbol_id, path, start_byte,
  end_byte)` seek；path 是 PK 等值前缀，游标用
  `(start_byte, end_byte) > (...)` 续页。`EXPLAIN QUERY PLAN` 单测断言
  `SEARCH ... USING PRIMARY KEY` 且含 `path=?`、无 `SCAN`、无 `TEMP B-TREE`；
  不先取 symbol 页再本地过滤，也不在 occurrence 证据扩展后过滤。
- **语义一致性**：选定 occurrence 后复用既有完整证据扩展、row/target/
  evidence 聚合预算与 partial 逻辑；与同 pin 的未过滤 `refs_for_symbol_page*`
  按 `loc.path == path` 过滤后的顺序、坐标、去重、alias/混合/未覆盖
  L1 fallback、逐行 evidence/partial 逐字段一致。`RefPathPage` 返回
  `limit`、`terminal`、`next_cursor`、`partial`、`budget_reached`/
  `budget_reason` 及实际工作计数 `posting_rows_fetched`、
  `ref_rows_scanned`、`target_rows_scanned`、`evidence_tuples_scanned`、
  `sqlite_vm_steps`。no-hit/路径不存在是完整空（`terminal=true`、
  `partial=false`、`posting_rows_fetched=0`），不读工作区/HEAD/CURRENT。
- **拒绝/不可用**：
  - 快照 pin 必须等于 Store 打开的 generation（缺 generation meta 报
    `SnapshotUnavailable`，错 pin 报 `SnapshotMismatch`）。
  - `RefPathCursor` 绑定 snapshot/symbol/origin/path 与最后 occurrence 坐标；
    跨任一条件续页报 `CursorConditionMismatch`；非法 path/limit/offset 分别报
    `InvalidPath`/`InvalidLimit`/`InvalidOffset`（limit 1..=1000、offset
    ≤10000；cursor 方法仅 offset=0）。
  - 仅接受 immutable read-only 固定 generation；writable/mutable Store 报
    `MutableStoreUnavailable`。旧格式缺默认/显式物化 posting 表或 marker 时
    报 `PostingsUnavailable { snapshot_id, required }` 并在错误中给出 fresh
    rebuild 指引；不隐式建索引、不写模式、不静默回退全表 scan，也不宣称旧库
    支持。既有未过滤查询在该场景仍保持原行为。
- **测试与规模证据**：`crates/xref-index/tests/refs_exact_path.rs` 6 项：
  默认/显式 origin/未知 origin/l1/L1 fallback/alias/重叠混合/未覆盖的完整
  unfiltered oracle 对照（路径前缀相同不同文件、字面 CJK/空格/`+`/`%`、
  NFC/NFD、同名目录、多 page size/offset/cursor、尾部/no-hit）；cursor
  绑定与输入/legacy/mutable 负控；dense occurrence 与 page budget partial；
  真实 Git A/B 快照 + 两 origin SCIP 夹具的逐行 oracle、rename 旧路径空、
  alias 与 L1 fallback；`store.rs` 另有 EXPLAIN QUERY PLAN 单测。
  10k→100k 非目标 posting 实测（每页 limit=20；括号内为真实
  `sqlite_vm_steps`，`posting_rows_fetched` 恒为 21，missing 为 0）：
  目标首页 1663/1663，目标高密度深页（cursor 在 10k 目标 occurrence 第
  9000 个之后，返回 20 行）1763/1763，missing path 13/13，显式 origin 首页
  1485/1485；非目标增长不增加 VM steps/访问行数。
  复现：`cargo test -p xref-index --test refs_exact_path` 与
  `cargo test -p xref-index --lib exact_path_postings_plans`。

## 9.8 `GET /api/v1/refs` 精确文件路径筛选 HTTP 接入（#143）

**范围**：薄 HTTP 适配 #141 库层 `Store::refs_for_symbol_page_with_exact_path` /
`refs_for_symbol_page_after_with_exact_path`；无 Web/MCP 入口、无新 route、
无 schema/格式升级。

- **显式 opt-in**：在现有 `/api/v1/refs` 增加可选参数 `exact_path`。未传时
  完全保持旧协议、旧 cursor（v1，`refs1:` + JSON 无 `exact_path` 字段）及
  旧未知参数/offset 行为不变。传入时只接受 `symbol_id`、`snapshot_id`、
  `limit`、`cursor`、`origin`、`exact_path`；`snapshot_id` 必填且不得为空或
  纯空白（`400 bad_request`），非空值按原始字面与固定加载 generation
  严格比对、不做 trim（带前后空白的错 pin 返回 `409 snapshot_mismatch`，
  不静默接受）；
  `limit` 默认 100、严格范围 1..=1000（不 clamp）；`offset` 拒绝（`400`，
  用 keyset cursor）；未知参数、重复参数（含编码后重复 key）、空
  `exact_path` 均为 typed `400 bad_request`。
- **路径解码与字面语义**：raw query 按一次 percent-decode + 严格 UTF-8
  校验（不写回、不二次解码；标准 form 编码下空格可用 `+`/`%20`，字面
  `+` 用 `%2B`，字面 `%` 用 `%25`）；`exact_path` 原样交给 #141 库校验
  （非空、≤4096 字节、规范化索引内相对路径，拒绝绝对路径/`..`/`//`/`\`/
  `:`/control/NUL），不做 glob、前缀/子串、大小写或 NFC/NFD 归一化，
  保持字面 CJK/空格/`+`/`%`。路径不存在或无命中是完整空，不读工作区/
  HEAD/CURRENT；不本地过滤、不重复证据扩展、不新增未过滤 scan。
- **响应契约（仅 exact_path 模式）**：返回 `snapshot_id`、
  `requested_symbol_id`、`exact_path`、`origin`、`limit`、`references`
  （与旧协议完全相同的行字段、完整证据/row-target-evidence budget/partial
  语义）、`next_cursor`、`terminal`、`complete`、`evidence_budget_reached`、
  `evidence_complete`、`response_bytes`、`partial_reason`、`work`（`posting_rows`、
  `ref_rows`、`target_rows`、`evidence_rows`、`sqlite_vm_steps`）。exact 模式
  不返回 `next_offset`。`terminal`/`complete` 仅在 occurrence 枚举完整且
  未被响应字节预算截断时为 true；`next_cursor` 仅真实 continuation 时非 null；
  空命中返回完整空（`terminal=true`、`complete=true`、`next_cursor=null`）。
  `evidence_complete` 只表示**本次实际返回的 references 行**的
  `evidence_partial`/`origins_truncated`/`untargeted_origins_truncated` 是否
  全部完整（保持旧 refs 语义），与页枚举截断/预算是否 reached 独立：
  page evidence/ref-row/target-lookup budget 达到时，库层把尚未开始的
  occurrence 延迟到下一页（`terminal=false`、`complete=false`、
  `evidence_budget_reached=true`、`partial_reason` 如 `request evidence
  budget reached`，cursor 从最后返回 occurrence 续页，不重不漏），但首页
  已返回的行仍完整，故 `evidence_complete=true`；单 occurrence 自身证据被
  截断（如 `evidence_partial=true`）时返回行证据不完整
  （`evidence_complete=false`），若 occurrence 枚举已终止仍可同时
  `terminal=true`/`complete=true`；响应字节预算截断时 `terminal=false` 且
  cursor 指向最后返回 occurrence。
- **cursor 双向隔离**：exact 模式 mint `v=2` cursor（附带 `exact_path`），
  绑定 snapshot/symbol/origin/exact_path 与最后 occurrence 坐标；旧 v1
  cursor 传入 exact 模式、exact v2 cursor 传入无 filter 模式均 typed
  `400 bad_request`；exact cursor 跨 path/symbol/origin 为 `400`，跨 pin
  为 `409 snapshot_mismatch`。现有 admission/queue timeout/limit/响应字节
  `2 MiB` 预算/单 item `256 KiB` 预算全部沿用。
- **旧格式/不可用**：固定 generation 缺 `ref_occurrence_keys`（默认）或
  `ref_origin_occurrence_keys`（显式 origin）表/marker 时返回
  `409 refs_exact_path_unavailable`（含 rebuild fresh snapshot/new output
  directory 指引，不隐式重建/不写/不回退全表 scan）；该错误码已加入共享
  `docs/api/schemas/error.schema.json` 的 closed enum，真实 HTTP 响应原样
  通过 Draft202012 schema 校验（`tools/test_api_v1_schema.py`）；未过滤
  旧查询在该场景仍保持原有 bounded fallback 行为。其余 exact-path typed
  `400`/`409` 错误沿用现有 error envelope/schema。
- **HEAD 与能力**：`HEAD /api/v1/refs?...` 显式返回 `405` + `Allow: GET`、
  空 body、零查询/零副作用。`/api/v1/capabilities` 发布
  `features.refs_exact_path=true` 与 `refs_exact_path` 能力对象
  （cursor_version=2、offset_supported=false、requires_materialized_postings=true、
  cursor_bound_conditions 等）。`POST /api/v1/context` 的 refs item 可选
  `exact_path`（#150）复用同一查询/响应与错误契约（见 §6.1），不新增
  endpoint 或预算。
- **测试与规模证据**：
  - `crates/xref-server/tests/refs_exact_path.rs` 6 项：默认/显式/未知/l1
    origin 下与旧 unfiltered HTTP 过滤后的逐行 JSON 对拍（前缀相同、CJK/
    空格/`+`/`%`、NFC/NFD、大小写、多 page size/offset 负控/空命中）；
    query 校验/重复/编码/跨条件 cursor 双向隔离/跨 pin/HEAD/带前后空白 pin
    不做 trim（409 `snapshot_mismatch`）/空或纯空白 pin 400；legacy 缺默认
    或 explicit postings typed 409 且旧查询仍工作；真实 partial occurrence
    的 `terminal` 与 evidence partial 区分；page budget 延迟完整行检查
    （首页 8 行每条 512 evidence 完整、`terminal=false`、
    `evidence_budget_reached=true`、`evidence_complete=true`、
    `partial_reason="request evidence budget reached"`，续页 2 行
    `terminal=true`，10 个坐标无漏无重）；10k→100k 非目标有效 refs 对照。
  - `tools/test_api_v1_schema.py` 增补真实 `xref serve` HTTP 对 legacy
    缺 `ref_origin_occurrence_keys` 的 exact_path 请求返回 `409
    refs_exact_path_unavailable`，响应原样通过 `error.schema.json`
    Draft202012 校验。
  - `crates/xref-cli/tests/refs_exact_path_serve.rs` 1 项真实 TCP
    `xref serve` + 真实 Git 两代 A/B + 两 origin SCIP 夹具：default/A/B/
    l1/unknown 全量逐行对拍 #141 库 oracle 与旧 HTTP 过滤行；alias、
    L1 fallback、真实 >512 targets partial、rename 旧路径空、dirty 工作树
    不影响 pinned 响应、literal 路径编码、跨 pin/path/symbol/origin/旧
    cursor、malformed/UTF-8、HEAD 405、legacy missing postings 负控。
  - HTTP 规模实测（limit=20；10k→100k 非目标有效 refs 两份都是相同值）：
    目标首页 `work={posting_rows:21, ref_rows:20, target_rows:20,
    evidence_rows:20, sqlite_vm_steps:1663}`；目标深页（cursor 在第 9000 个
    occurrence 后）`1763`；missing path `posting_rows:0, ref_rows:0,
    target_rows:0, evidence_rows:0, sqlite_vm_steps:13`；显式 origin 首页
    `1485`。HTTP `work` 与 #141 库层同页实测逐字段相等，无新增未过滤
    scan。

## 9.9 `GET /api/v1/refs` 与 context refs 成功响应共享契约（#187）

`docs/api/schemas/refs-response.schema.json` 收敛现有 `GET /api/v1/refs`
200 与 `POST /api/v1/context` `kind=refs` 且 `ok=true` 时的成功 `data`；
不改变生产响应、查询/排序/分页/预算、MCP、transport 或 Web。两者确实共享
同一对构造器，但 **legacy 无路径模式与显式 `exact_path` 模式不是同一顶层
shape**，schema 用闭集 `oneOf` 显式分为两个互不混用分支：

- **legacy 分支**（11 字段）：`snapshot_id`、`requested_symbol_id`、
  `references[]`、`next_cursor`（非空字符串或 null）、`next_offset`（1..10000
  或 null，仅 offset/首屏请求可非 null）、`complete`、
  `evidence_budget_reached`、`evidence_complete`、`response_bytes`
  （0..2097152）、`partial_reason`（非空字符串或 null）、3 字段 `work`
  （`ref_rows/target_rows/evidence_rows`）；不允许 `exact_path/origin/limit/
  terminal`。
- **exact_path 分支**（14 字段）：共享字段之外含 `exact_path`（1..4096 码点，
  HTTP 仍按 4096 UTF-8 字节校验）、nullable `origin`、严格 1..1000 `limit`、
  `terminal` 布尔值和 5 字段 `work`（`posting_rows/ref_rows/target_rows/
  evidence_rows/sqlite_vm_steps`）；不允许 `next_offset`。
- **共享 reference 行**（22 个必填字段，闭集）：`path/kind`、
  `status=resolved|ambiguous|unresolved|unsupported`、
  `relation=primary|candidate|mixed|alias_primary|alias_candidate|alias_mixed|
  other`、nullable `target_symbol_id/target_rank`、unique `origins[]`、
  `primary_conflict/primary_is_final/evidence_partial/candidates_truncated`、
  nullable `partial_reason`、unique `untargeted_origins[]`、nullable
  `confidence=heuristic|null` 与 `confidence_scope=current|import|null`、六个
  非负 u32 byte/line/UTF-16 坐标、可选 `origins_truncated`/
  `untargeted_origins_truncated`（仅 const `true`）、`evidence[]`（最多 512
  项，9 字段闭集：`origin`、`target_symbol_id/raw_target_symbol_id/rank`、
  `confidence=heuristic`、`confidence_scope`、`status`、evidence `relation`、
  `via_alias`）。
- **schema 可表达不变量**：`complete=true ⇔ next_cursor=null`（exact 还
  `terminal==complete`）；`complete=false` 要求非空 cursor 与非空 references；
  legacy `complete=true` 要求 `next_offset=null`。
  `evidence_budget_reached=false` 要求 `partial_reason=null` 且
  `evidence_complete=true`；非空 `partial_reason` 或
  `evidence_complete=false` 要求 `evidence_budget_reached=true`；后者为 true
  时至少满足其一。`evidence_complete` 与所有行截断旗标的 `contains` 双向耦合。
  行级 `evidence_partial ⇔ partial_reason 非空`；
  `primary_is_final=true` 要求无任何 partial/truncation 指示，false 要求至少
  一个指示；`relation=other` 耦合 target/rank/confidence/scope 全 null，非
  other 要求整数 target id，`primary/alias_primary` 要求 `target_rank=0`；
  confidence 与其 scope 成对出现；`origins` 仅在 `origins_truncated=true` 时
  可为空；非 other 完整行要求非空 evidence；`references=[] ⇔
  response_bytes=0`；完整行（`evidence_partial=false`）还可表达 evidence
  方向/选中关系：other 行证据必须全为 other，alias 行必须含 alias 证据且不得
  含 direct 证据，direct/mixed 行必须含 direct 证据（direct+alias 必须选
  direct；partial 前缀不套用）；evidence `primary/alias_primary ⇔
  status=resolved,rank=0`（candidate 类相反）。
- **标准 JSON Schema 无法表达的跨字段不变量**由独立语义 oracle
  （`tools/test_api_v1_schema.py` 的 `check_refs_data_semantics` /
  `check_refs_cumulative_pages`）及负控验证：请求 echo
  （snapshot/symbol/exact_path/origin/limit）；exact 分支每行
  `row.path == data.exact_path`（字面范围隔离）；legacy/exact 返回行数不超过
  请求有效 limit；`response_bytes` 等于 references 紧凑序列化字节数之和；
  `refs1:` cursor 解码后的 v1/v2 版本、
  snapshot/symbol/origin/exact_path 与最后 occurrence 坐标绑定；occurrence
  按 `(path,start_byte,end_byte)` 全局严格有序且跨页无重复/无遗漏、末页
  `complete=true`；raw Git blob 的 byte/line/UTF-16 坐标 oracle；evidence
  排序、`via_alias` 与 raw/target id 关系、evidence 相对请求 symbol 的身份、
  complete 行从 evidence 独立推导 requested 优先于单 alias、alias 仅在无
  direct 时选用、两者皆无才 other（不先信 row target id；partial 不从前缀
  过度推断）、scalar relation/rank/confidence/scope/status 与所选 evidence 汇总一致、
  origins/untargeted_origins 排序唯一且未截断时等于 evidence 与
  untargeted 来源并集。
- **真实 TCP 测试与合法控制**：`tools/test_api_v1_schema.py` 新增
  `RefsDataContractHttpSchemaTest`（真实 Git A/B 固定 snapshot、两个实际
  SCIP origin、L1 fallback、同名异 symbol/跨 pin、dirty/未来 C 排除、
  CJK/空格/`+`/`%`/NFC/NFD 字面路径、UTF-8/UTF-16 emoji 坐标、
  default/explicit/l1/未知 origin、legacy offset/v1 cursor 与 exact v2
  cursor 续页、complete/empty/no-hit/terminal、真实单 occurrence 600→512
  evidence partial 与聚合 page budget partial 原因、旧 format-22 缺
  origin posting 的 legacy fallback/exact default 及 typed
  `refs_exact_path_unavailable` sibling 隔离、cursor 模式/跨 pin 隔离）。
  mutation 双向覆盖缺字段/额外字段/类型/null/enum/静态范围/分支混用/续页与
  partial 耦合；语义 oracle 负控篡改 response_bytes、echo、cursor payload、
  行顺序/坐标、evidence 顺序身份 scalar、跨页重复/缺失/乱序等；保留真实
  零结果、终页、历史 format22 兼容、evidence 部分降级合法控制。OpenAPI 只补
  既有 `GET /api/v1/refs` 一条 path（path set 8→9，不新增 API）；
  `relationships` 成功 data 在 #189 接入共享 schema，错误分支无 data。

## 9.10 `GET /api/v1/relationships` 与 context relationships 成功响应共享契约（#189）

`relationships-response.schema.json` 为既有 `GET /api/v1/relationships` 200
响应与 `POST /api/v1/context` 中 `ok=true` 的 `kind=relationships` data 提供
**同一闭集契约**；不改生产 handler/查询/预算/排序/MCP/Web/请求 shape，不增
路由。OpenAPI 只补已存在且仅 GET 注册的 `/api/v1/relationships`（path set
9→10）；该 route 没有显式 HEAD 405 handler，axum 对 GET 注册默认接受 HEAD：
同一参数校验/查询状态码、响应头同 GET、body 为空（不照抄 refs 的显式 405）。

- **唯一共享形状（无分支）**：GET 与 context 都调用同一个
  `relationship_page_json`。顶层 7 字段闭集：`snapshot_id`（非空 string）、
  `symbol_id`（Rust i64 全范围）、`direction`（仅 `incoming`/`outgoing`，生产
  不支持 `both`）、`origin`（string 或 null，过滤回显）、`limit`（严格
  1..100，默认 20，不 clamp）、`edges[]`（最多 100）、`truncated`（bool）。
  无 budget/partial/cursor/continuation/total/kind 过滤字段；context
  budget/deadline 耗尽仍转 item error，绝不返回部分 relationships 成功 data。
- **edge 12 字段闭集**：`relationship_id`、`origin`、`source_symbol`、
  `target_symbol`、`source_symbol_id`、`target_symbol_id`、`source_file_id`、
  `source_file`、`is_reference`、`is_implementation`、
  `is_type_definition`、`is_definition`。`relationship_id`/endpoint symbol id
  必填 i64 全范围（SQLite rowid/外键 symbol id 在 schema 校验中不保证正数，
  不预设 `minimum:1`）；`origin` 与 producer raw `source_symbol`/
  `target_symbol` 原文必填 string；`source_file_id` 必填非 null i64
  （format-22 DDL `INTEGER NOT NULL` 且 `Searcher` load 的
  `verify_relationship_schema` 拒绝 nullable DDL；full i64 range），
  `source_file`（string 或 null）在可加载的 dangling `source_file_id` 无法
  join `files.path` 时为 null（id 仍为整数），不伪造 target 文件字段；四个
  SCIP flags 必填 bool。**没有** range/span/location/evidence 数组/坐标字段，
  不虚构生产未提供的关系种类或位置。
- **schema 可表达不变量**：闭集 required/`additionalProperties:false`、类型、
  direction enum、limit 1..100、edges maxItems 100、`truncated=true` 要求
  edges 非空、空 edges 要求 `truncated=false`。
- **动态/跨字段不变量（独立语义 helper，不在 schema 硬塞）**：
  `len(edges) <= limit`；`edges` 按 `relationship_id` **严格升序且无重复**
  （SQL 显式 `ORDER BY r.id`，`id` 为唯一主键）；`truncated=true ⇔ SQL limit+1
  探测发现还有更多行`，此时 `len(edges)==limit`；`truncated=false` 允许
  `len(edges)<=limit`，包括恰好等于 limit 但确无下一行；请求 echo
  `snapshot_id`/`symbol_id`/`direction`/`origin`/有效 limit；**无条件**校验
  每 edge 的 selector membership（不依赖是否传入 expected_edges：incoming
  `edge.target_symbol_id == 请求 symbol_id`、outgoing
  `edge.source_symbol_id == 请求 symbol_id`、origin 非 null 时
  `edge.origin == origin`；self-loop 合法）；每 edge 的
  origin/raw source/target/flags 与独立构造的原始 SCIP facts（重复同
  endpoints+flags 折叠为一行且 provenance 取最小 source file id；同
  endpoints 不同 flags 保留为不同边）对拍；endpoint symbol id 与独立
  canonical symbol key 查询一致（含 per-origin local symbol 与同名不同
  identity 的 L1/SCIP symbol）；`source_file_id`/`source_file` 与固定 Git
  树路径 oracle 或 copied dangling provenance 的 null 控制一致；外部无位置
  target 保留 raw 证据但不产出 range；同参数 GET/context 成功 data 全字段
  相等。
- **真实 TCP/Git/SCIP 测试**：`tools/test_api_v1_schema.py` 新增
  `RelationshipsDataContractHttpSchemaTest`：真实临时 Git A/B 固定 snapshot
  （future C + dirty worktree 不可见）、两个实际 SCIP origin、同名异 identity
  的 L1/SCIP/local endpoint、incoming/outgoing、origin 过滤与未知 origin
  空页、L1 空页、默认/显式 limit 与 truncation 边界（含 len==limit 且
  truncated=false 与 truncated=true）、重复/冲突证据、Unicode raw symbol 与
  字面 Unicode/空格/`%` source path、external 无位置 target、missing/wrong
  pin、未知 symbol（GET 404/context item error，绝不空成功）、非法
  direction（含 `both` 且不回显输入）与 limit 0/101/负数、旧 format-22
  copied snapshot 缺 origin 复合索引（无 origin GET 仍 200；带 origin GET
  409 `relationship_origin_index_missing` 带索引名/fresh/re-import 指引，
  context 隔离 item error 无 data）、copied snapshot dangling
  `source_file_id` 产生合法 `source_file=null`、copied nullable
  `source_file_id` DDL/null 行被真实 CLI load 以 `symbol_relationships.
  source_file_id must be NOT NULL` 拒绝、GET/context 全字段对拍、
  context sibling 保留、以及该 GET-only route 的 HEAD 行为（同 GET 状态/
  响应头、空 body、不返回显式 405）。缺 `symbol_relationships` 表的空成功
  分支因 `Searcher` 加载前 `verify_relationship_schema` 拒绝而 HTTP 不可达；
  合法空页仍由 schema/helper 控制覆盖。schema 双向 mutation 覆盖缺/多字段、
  类型/null/enum/静态边界/truncated-empty 耦合；语义 helper 负控篡改 echo、
  limit/truncated 关系、行顺序/重复 id、flags/raw/endpoint id、source file
  provenance 等。既有 41+ Python schema suite、请求/MCP/transport 语义与
  所有响应 shape 不变。

## 9.11 `GET /api/v1/workspace` 身份与捕获期 provenance 共享契约（#190）

`docs/api/schemas/workspace-response.schema.json` 为既有 `GET /api/v1/workspace`
200 响应提供闭集契约；无生产改动、无新字段/路由。OpenAPI 只补该既有 GET-only
path（path set **10→11**）；与 relationships 同类，该 route 无显式 HEAD 405
handler，axum 默认对 HEAD 执行同一 GET 语义并去 body（同 status/headers、空
body），文档如实记录而非 405。

- **请求/错误**：`snapshot_id` 可选；省略读取当前已加载内存快照，出现（含空
  串/空白）按字节原样比较、不 trim；不匹配返回 typed `409 snapshot_mismatch`，
  不读磁盘 CURRENT/live Git HEAD/worktree/其它 retained generation；错误正文
  不泄漏外部路径。
- **顶层 6 闭集字段**：`snapshot_id`（非空 string）、`generation`（非空
  string，响应与 snapshot_id 同值）、`repositories[]`、`selection`、
  `source_revision`、`runtime_build`。`runtime_build` 为运行 binary 的
  `version/commit/dirty/index_format`（与同进程 `/api/v1/capabilities.build`
  对拍），明确不是语料 revision，不得冒充 `source_revision`。
- **`source_revision` 联合**（顶层与每 repository 共用）：
  - `unknownSourceRevision`（7 闭集字段、无 `capture`）：描述
    `unknown_source_revision` 构造结果：`schema_version=1`、
    `kind/status="unknown"`、commit/observed_head/dirty=null、非空 reason；
    legacy manifest 缺块与 unsupported/missing/malformed 块降级到此。
  - `capturedRevision`（#192 生产归一化）：生产 `normalized_source_revision`
    只接受严格支持的形态——exact 8 字段 + full 16 字段 capture（`git`
    clean/dirty/unknown 或 `directory` unknown）或 exact 8 字段 + minimal
    2 字段 capture（`kind/status="unknown"` 的未验证 mount）；exact 7 字段
    unknown 旧形态原样保留。version1 partial/extra/坏 OID/fingerprint/count/
    coupling/不支持 kind/status/version 一律替换为构造的 7 字段 unknown，不再
    原样 clone 或保留 extra。full/minimal 的 `captured_files` 必须等于该仓库
    固定快照实际 mount 文件数（snapshot 加载时预计算，不在 GET 扫描；顶层
    等于实际索引文件数 `file_count`）；clean/dirty/unknown 的 null/identity/
    observed-head、capture sample/count/trunc/head 等式及 40/64-hex commit 与
    64-lowercase blake3 fingerprint 由生产严格校验；semantic helper/独立
    manifest/Git oracle 另做动态等式与预期响应逐字段对拍。`workspace-response.
    schema.json` 已同步收紧为 exact 7-field unknown / exact 8+full16 /
    exact 8+minimal2 closed 分支：kind/status enum 与 clean/dirty/unknown/
    directory 静态 null/identity/zero 耦合、40/64-hex OID 与 64-lowercase
    blake3 模式、sample maxItems 均由 schema 直接拒绝伪 clean/header-only/
    partial/extra；动态 commit==observed/head_before==head_after、count 等式、
    stable-false 精确 sample 长度等由 helper/oracle 校验。
- **`repositories[]` 10 闭集字段**：`name` 非空、`mount` 非空 string 或 null
  （null 仅 legacy fallback）、`files` u64、`revision` 为 `"unknown"` 或
  40/64-hex Git object id（严格身份由 raw Git oracle 校验）、
  `revision_status=clean|dirty|unknown`、nullable `observed_head`（OID 或
  null）/`dirty`、非空 `reason` string、`revision_override` null 或闭集
  `{source:"local_manifest", form:"extend_project", declared_revision:非空
  <=1024码点}`（parser/helper 另限 UTF-8 字节<=1024、非空白/无控制字符，仅
  声明元数据绝不成为实际 revision/commit/observed_head）、`source_revision`
  联合。`revision_status`/`revision`/observed/dirty/reason 从
  `source_revision` 的生产派生关系由 helper 对所有 payload 校验，独立期望
  oracle 拒绝错误 clean/dirty commit、override 冒充实际身份、同名 mount 篡改；
  helper 另拒绝非规范化 mount、空/控制字符 name 与非法 override 声明。严格
  schema 另强制 `mount=null ⇒ source_revision=exact unknownSourceRevision、
  revision/revision_status="unknown"、observed_head/dirty/revision_override=
  null`；helper 拒绝 legacy null-mount 与正常 mounted repo 混杂列表，真实
  whole-block legacy 与正常同名异 mount 保留。
- **`selection`**：null 或闭集 5 字段 `schema_version=1`、`kind=
  "openxref-manifest-mount-subset"`、`mode="explicit_mounts"`、非空 unique
  `selected_mounts[]` string、u64 `captured_files`；合法选区还要求 mount 严格
  升序且等于归一化 repositories mount 顺序、`captured_files` 同时等于
  repositories `files` 之和与固定快照实际 `file_count`；无选区/legacy/畸形、
  计数不一致或不支持选区为 null。非选区全量允许 unowned 根文件存在，不强制
  sum(repo.files)==全局计数。workspace_repositories block 显式要求
  `mode="repo_manifest_mounts"`，未知/缺失 mode fail-closed 到 legacy fallback。
- **动态 oracle**（`check_workspace_data_semantics`）：不信任 payload 自报
  summary；与固定 manifest + SQLite 实际 captured files + raw Git commit/blob
  + `/api/v1/capabilities.build` 独立构造的完整预期响应逐字段相等；并从
  `source_revision` 推导 repo scalar（revision/status/observed/dirty/reason）、
  校验 clean commit==observed_head/head_before/head_after、matched_head_blobs==
  captured_files、modified/untracked/dirty 样本与计数/trunc 方程、mount 唯一、
  selection selected_mounts 排序唯一且恰等于 repositories mounts、
  sum(files)==captured_files 且 captured_files==实际总数（expected_captured_files
  非空优先，否则 top source capture.captured_files；无 expected 整 payload 的
  协调变异同样拒绝）；非选区允许 unowned root 文件，仅要求 sum(repo.files)<=
  实际总数；minimal/full capture captured_files 与固定快照预计算实际 mount
  归属文件数（不信任 manifest files summary）及 top-level 实际文件数一致；
  worktree_dirty_sample 取 before 前 20 条而 count=
  max(before,after)，真实 before→after 状态增长可合法产出空/短 sample +
  count>len + truncated=true（减少控制 sample=count/truncated=false；稳定
  changed=false 时要求 len==min(count,20)，稳定 dirty 短 sample 变异由 helper
  拒绝），两者有真实 Git wrapper 捕获期变化控制；commit/observed/head/
  fingerprint 的 terminal-LF 与一致 identity 污染由严格 schema 的 OID/
  fingerprint 模式及 helper 长度/字符校验双重拒绝。负控覆盖 header-only/
  partial/extra 伪 clean、跨代 identity、同名 mount 互换/替换、clean commit
  错误、override 冒充 revision/UTF8 字节/控制字符/空白声明、runtime_build
  commit 冒充 source、clean capture count/head coupling、capture trunc/head_
  changed 篡改、selection count/重复 mount、response-only 协调 selection/repo/
  capture count 篡改（无 expected 整 payload）、null mount + clean identity
  schema 拒绝、null-mount legacy 与 mounted repo 混杂列表 helper 拒绝等。
- **真实 TCP/Git/.repo 测试**（`WorkspaceContractHttpSchemaTest`）：真实临时
  workspace（标准 `.repo/manifest.xml` include stub + manifests/default.xml、
  `shared/project` 同名两 mount 同相对路径不同 raw blob/commit、unique 项目
  local_manifest extend_project override、非 Git mount、缺失 mount、根 unowned
  file）；同一 index 固定 A/B/C（A 全 clean；B mount-one empty-commit 移动 HEAD
  + mount-two 未提交 dirty + override v2；C mount-two commit clean + override
  v3），之后 live HEAD 再移至 D 且 dirty worktree；`--snapshot A/B` retained
  server 与 CURRENT C server 输出不读 live Git/HEAD/dirty，并对拍记录的真实
  Git commit/raw content/blob；`--mount mount-one/` 规范化子集 selection 仅
  selected mount、selected_mounts=["mount-one"]、captured_files=1；普通 clean
  Git root、dirty Git root、非 Git 目录 root；legacy（无 source_revision/
  workspace_repositories -> repo_counts fallback mount null/unknown/legacy
  reason）、unsupported source_revision version+malformed capture、unsupported
  workspace_repositories block、malformed entry、unsupported revision_override、
  missing per-repo source_revision、bad selection -> null；#192 新增真实
  loadable partial/extra source_revision（top-level partial 5 字段 capture+
  forward extra、header-only repository clean）归一化为 7 字段 unknown、坏
  OID/fingerprint/count、空/控制 name、重复/非法 mount、非法 override
  （控制字符/UTF-8>1024 字节/空白）、selection extra/duplicate/unsorted/未知
  mount/count 不一致 -> legacy fallback 或 null；block bogus/missing mode 与
  per-repo files/协同 count 篡改 -> legacy fallback + selection null；合法
  unowned root file 非选区正控与同名异 mount 独立计数保留；实际 `format=21`
  复制 index 被 CLI serve loader 以 incompatible
  format 21 (expected 22) 拒绝（与可加载降级区分）；无 pin/正确 pin、empty/
  whitespace/wrong/padded pin typed 409 无路径泄漏、GET-only HEAD 默认 200/409
  空 body；schema/helper 双向 mutation 覆盖缺/多字段/type/null/enum/静态范围
  （selection unique/bounds、override/runtime_build、repository 闭集字段/enum）、
  captured 字段/commit/capture 形状的 schema-or-helper 拒绝、capture 字段/
  样本/fingerprint/head 标记、clean-dirty-unknown 派生关系及上述动态 oracle
  负控。既有 45+ Python schema suite、
  请求/MCP/transport 与所有响应 shape 不变；继续只做本 endpoint 契约，不宣称
  capabilities/snapshots/跨项目 federation 或远程 transport。

## 10. `GET /api/v1/tree`

旧请求：`path?`（目录前缀）、`depth?`（默认 1，上限 3）、`snapshot_id?`。
不带新分页参数时响应与行为完全兼容旧契约：

返回：`entries[]`（`path`、`dir`、`lang`、`size?`、`mtime?`）。目录项只带
`path/dir`；文件项带 `lang`、字节大小 `size` 和 epoch 毫秒级 `mtime`。仅返回
已索引文件，不是完整磁盘目录。

**显式 opt-in 直接孩子分页（`limit` / `cursor`）**：

- `limit`（1..=500）显式开启分页；仅支持有效 `depth=1`（`depth` 省略/1/被旧
  规则 clamp 到 1 均可，`depth=2/3/99` 等搭配 `limit`/`cursor` 返回 400）。
  顺序保持目录在前、文件在后，各自按完整 path 排序；只分页直接孩子，不做递归
  分页。
- `cursor` 是服务端返回的不透明 `tree1:` token，绑定 `snapshot_id`、规范化目录
  （path 去除首尾 `/`）与上一页最后的 `(dir|file, path)` 边界；`cursor` 必须与
  `limit` 同时提供（仅 cursor 无 limit 返回 400）。携带 cursor 但游标 snapshot
  与 loaded snapshot 不一致返回 `409 snapshot_mismatch`；目录切换/非法/篡改
  cursor 返回 `400 bad_request`。cursor 是边界而非偏移，跨页可改变 `limit`
  （仍须合法），拼页结果与不分页完全一致。服务端生成的响应 cursor 严格为五字段
  JSON `{v:1,snapshot_id,dir,after_kind,after_path}`（`v` 必须是整数 1、无重复/
  额外键）；独立语义 checker 拒绝 `v:1.0`/额外键/重复键的响应 cursor；既有输入
  decoder 兼容性保持不变（额外输入键仍忽略、float/重复键 typed 400）。
- 条目按 `(dir, path)` 去重（同 kind 重复 path 拒绝）；正常 Git 树不可能同一路径
  同时是文件与目录，但可加载 SQLite `files` metadata 边界（loader 不拒绝
  file-prefix-as-dir）可同时产生 `dir=true` 与 `dir=false` 同 path 两项，schema
  `uniqueItems` 与独立 helper 的 `(dir,path)` 唯一性均接受该合法响应；不改生产
  loader。
- 分页响应：`{"snapshot_id":"...","entries":[...],"complete":true|false,
  "next_cursor":"tree1:..."|null}`；`complete=true` 时 `next_cursor=null`；
  非末页 `entries` 非空。不存在 path/文件前缀是合法末页空列表。
- 实现：基于不可变 `PathDirectoryIndex` 已排序向量做二分定位，只物化当页
  `<= limit` 项，不复制/排序整个目录；`work` 诊断计数（库内测试）每页只含
  二分探测 + 当页项。`/api/v1/capabilities` 增加
  `limits.tree_page_size_max=500` 与
  `features.tree_direct_children_pagination=true`。旧 `depth>1` 不分页行为
  与响应字段（无 `complete`/`next_cursor`）保持原样。

**#207 契约 formalize**（仅既有默认 `GET /api/v1/tree`，不涉及
`/tree/descendants` 或 opt-in retained adapter）：

- 两种闭集成功形态：无 `limit` 且无 `cursor` 为 legacy
  `{snapshot_id, entries}`，**不施加 500 项页大小上限**（真实 503 direct
  children legacy 必须全部返回）；提供 `limit` 或 `cursor` 为分页
  `{snapshot_id, entries, complete, next_cursor}`。OpenAPI 新增第 17 条既有
  路径与 `docs/api/schemas/tree-response.schema.json`（根 `oneOf` 两形态），
  独立 helper `check_tree_data_semantics` 校验静态 shape 及可选
  request/SQLite context（成员/顺序/捕获值/完整性/cursor 绑定）。
- 请求：`path?` 缺省 root，仅做 `trim_matches('/')`（首尾 `/` 去除），**不是**
  descendants 的 canonical path 解析（`.`/`..`/内部重复 `/` 不归一化；文件/
  未知前缀返回 200 空 `entries`）；`depth?` 合法非负整数，legacy 有效值
  `clamp(1,3)` 缺省 1；分页仅有效 `depth=1`（`depth=0` clamp 为1可配分页，
  `depth=2/3/99` 配 `limit`/`cursor` 返回 400）；`limit` 严格 `1..=500` 不
  clamp；`cursor` 必须与显式 `limit` 同时出现；未知普通 query 参数忽略；缺失/
  重复/非法 numeric 等提取期 400 在 handler 前；`snapshot_id` 精确字节校验
  （不 trim），空/空白/未知 pin 409 `snapshot_mismatch`，可解析 query 的
  depth/limit/cursor 语义错误在 pin 校验之后（`snapshot_id=wrong&limit=0` →
  409，`snapshot_id=wrong&limit=abc` → 提取期 400）。
- 条目闭集 `path,dir,lang,size,mtime`：`dir=true` 时 `lang/size/mtime` 均为
  `null`；`dir=false` 时 `lang` 为已存 `files.lang` 字符串（TEXT NOT NULL，
  opaque）、`size` 为 `TreeEntry.size: Option<u64>`（`FileMeta.size`，完整
  u64 范围，与 files HTTP 的 SQLite i64 不同）、`mtime` 为捕获
  `files.mtime` i64（Unix ms；完整 SQLite i64 范围，非 Git commit/非当前
  stat）。legacy 顺序为**全部目录先按 full path UTF-8 字节序，再全部文件同序**
  （含 depth2/3）；分页 direct children 同序；不枚举 `.git`/未跟踪/worktree
  额外文件。字符串（snapshot_id/path/lang）按 loader opaque 文本接受，不使用
  `$` 正则臆造末尾 LF 约束。
- `tree1:` cursor 为 hex(JSON `{v:1,snapshot_id,dir,after_kind,after_path}`)，
  stateless 无历史 session；decode 校验版本/UTF-8 字节长度 ≤4096/NUL/kind/
  非空边界/非 root 前缀目录边界；响应 `complete == (next_cursor == null)`，
  `complete=false` 必须非空页且 `next_cursor` 非空；`next_cursor` 绑定
  response snapshot_id、规范化请求目录（`trim('/')`）与最后 entry 的
  `(dir|file, path)`。合法手造任意 lexicographic boundary 不要求对应现存
  direct child（既有 `upper_bound` 语义）；跨 snapshot cursor 409
  `snapshot_mismatch`，同代错目录/坏 hex/payload/不支持版本/非法 boundary
  400。schema 只约束 shape/页长/元数据耦合，不冒充 cursor 语义。
- GET-only 默认 HEAD fallback（同 status/header、空 body）与 POST/PUT/
  DELETE/PATCH/OPTIONS 405 不变；typed error envelope 不变。无生产
  query/route/index/CLI/MCP/Web 改动。

## 11. `GET /api/v1/include`

请求：`path`、`target`（均必填 opaque decoded string，响应原样回显；不因
builder 习惯限制空/CR/LF）、`line?`（0-based `u32`，最大 4294967295）、
`quoted?`（默认 false）、`snapshot_id?`。`path` 是已加载固定 snapshot 中的
索引路径而非任意磁盘路径查找；不存在返回 `404 not_found`。

- `line` 提供时用 `line.saturating_add(1)` 查真实 SQLite indexed include
  occurrence（精确匹配 file + line + target + quoted；`quoted` 按 SQLite
  原整数值精确比较）；不匹配返回既有
  HTTP 200 `status=unresolved`、`reason="no indexed include occurrence at
  this line"`、`targets=[]`、`truncated=false`（`line` 必非 null）。省略/line
  null 时是既有 heuristic target lookup，不做 occurrence 校验（不声称已验证）。
  `line=4294967294`/`line=u32::MAX` 均饱和映射到 SQL line `4294967295`
  （不回绕、响应原样回显请求 line）；正常 builder 不会生成该 SQL line，
  loadable metadata 存在该行时按精确匹配命中，否则按无 occurrence 返回。
- 同一行可有多个 import（例如 Python `import a, b`），按 target 精确匹配，
  不取该行第一条。
- `origin` 当前未实现；显式传入（**包括空值 `origin=`**）返回 `400
  bad_request`，不会静默按所有 origin 合并结果冒充限定结果。其他未知 query
  参数忽略；缺失/非法/重复 known 参数在提取期 400 先于 handler pin；可解析
  `snapshot_id` 精确字节匹配（不 trim；空/空白/未知 409 `snapshot_mismatch`）
  先于 origin/源文件检查。
- **成功闭集**（`include-response.schema.json`，#209）：
  - 正常形态 `{snapshot_id,path,line,target,truncated,status,targets}`：`line`
    原样回显请求值或 null；`targets[]` 为 `{path,line:0,character:0}`（目标
    坐标恒 0/0），按路径 UTF-8 字节序排序并去重；`status` 与计数耦合：空
    targets ⇒ `unresolved`/`truncated=false`，1 项 ⇒ `resolved`/`false`，
    2..64 项 ⇒ `ambiguous`，`truncated=true` ⇒ 必须恰 64 项且 `ambiguous`；
    64 项且 `truncated=false` 合法（候选上限不是精确总数）；正常
    `unresolved` **没有** `reason` 字段。
  - invalid occurrence 形态额外固定 `reason`：`line` 必非 null、
    `status=unresolved`、`truncated=false`、`targets=[]`；其它场景不得出现
    `reason` / 错 literal / line null。
- `MAX_INCLUDE_CANDIDATES=64`：仅当真实去重候选数 >64 时截断并
  `truncated=true`（64 项不截断）。路径解析保留既有启发式行为：quoted/relative
  `../`、`./`、精确路径、qualified 目录限定只匹配完整 `/{target}` 后缀（不退化
  为无关 basename）、unqualified basename、Case 保留（`Foo.h` 与 `foo.h`
  不同）、target backslash→slash 归一化、Java/Kotlin dotted package-qualified
  候选（非代码资源不抢占）；不宣称真实编译器 include resolution。Kotlin
  parser 可能没有 indexed occurrence 行：省略 line 的 heuristic 可解析，提供
  line 则按无 occurrence 返回 invalid occurrence。GET-only 默认 HEAD fallback
  与 POST/PUT/DELETE/PATCH/OPTIONS 405 不变；无生产 resolver/query/SQL/route/
  CLI/MCP/Web/index 改动。

**#209 契约 formalize**：OpenAPI 新增第 18 条既有路径 `GET
/api/v1/include` 与 `docs/api/schemas/include-response.schema.json`（根
`oneOf` 正常/invalid occurrence 形态）；独立 helper
`check_include_data_semantics` 校验闭集 shape、opaque 回显、u32 line、状态/
计数/truncated 耦合、target 坐标/UTF-8 字节严格排序**与真正去重**（相邻
重复也拒绝），并在提供 request/SQLite oracle context 时校验 snapshot/path/
line/target/status/truncated/targets/reason 精确相等。oracle 对 `quoted`
比较 SQLite 原整数值而非 bool coercion，并覆盖 loadable metadata
`quoted=2` 负控与 row `line=u32::MAX` 的 saturating 匹配/回显边界（明确不是
正常 builder 产物）。

## 12. 本地只读 MCP stdio 适配器（#42）

`xref mcp [--backend <url>]` 是最薄的本地只读 MCP stdio 适配器，默认
`--backend http://127.0.0.1:7890`。backend 固定由 operator 启动参数配置，工具
参数不能覆盖；只接受 `http://` 的 loopback host（`127.0.0.0/8`、`::1` 或仅解析到
loopback 的 `localhost`），拒绝非 loopback、带 path/query/userinfo 的 URL；启动
失败非零退出且不写 stdout，不访问其他网络。

- 传输：stdin/stdout 上的逐行（newline-delimited）JSON-RPC 2.0；stdout 只输出
  协议响应，诊断/错误都在 stderr；通知（如 `notifications/initialized`）不产生
  响应。
- 方法：`initialize`、`notifications/initialized`、`ping`、`tools/list`、
  `tools/call`；支持协议版本 `2025-06-18`/`2025-03-26`/`2024-11-05`，未知版本
  回退 `2024-11-05`；不支持的方法返回 JSON-RPC `-32601`，解析失败 `-32700`，
  非法 request `-32600`，未知工具/非法 params `-32602`。不实现 resources/prompts/
  远程 transport。
- 仅暴露二十九个工具（`tools/list` 只返回这二十九个；均标注 `readOnlyHint=true`、
  `destructiveHint=false`、`openWorldHint=false`；其余二十七个无状态只读工具
  标注 `idempotentHint=true`，仅两个单次消费显式分页工具
  `openxref_file_history_pages` 与 `openxref_directory_history_pages` 标注
  `idempotentHint=false`——续页 token 单次消费，丢失 continuation 响应不可盲目
  重试，重放会得到 typed 409 `file_history_page_conflict`/
  `directory_history_page_conflict`（终态 410 `file_history_page_unavailable`/
  `directory_history_page_unavailable`），必须用显式 pinned `snapshot_id`
  重新发起首屏请求；其余 27 个工具行为不变）：
  - `openxref_workspace`（#135）：唯一允许显式不带 pin 的发现工具，必填
    `mode`（JSON Schema `enum=["discover","pinned"]`，缺省/未知/非字符串本地
    typed 400），可选 `snapshot_id` 仅用于 `pinned`。`discover` 禁止传
    `snapshot_id`（包括空串/null/非字符串；出现即本地 typed 400，不忽略），
    只发送一次固定 `GET /api/v1/workspace`（无 query），返回 operator 配置的
    单一 loopback backend **当前已加载**的 `snapshot_id`，绝不读取磁盘
    `CURRENT`/全局项目目录/其他 retained generations，且不缓存为隐式 pin。
    `pinned` 必须提供非空 `snapshot_id`，只发送一次
    `GET /api/v1/workspace?snapshot_id=<一次百分号编码的原值>`，200 响应校验
    `response.snapshot_id == requested snapshot_id`；后端错 pin 409 与 200
    返回不一致均本地/原样 typed `409 snapshot_mismatch` + `_meta.hint` re-pin
    提示，不重试、不自动 re-pin、不预发其他请求。`structuredContent` 为
    `{mode, snapshot_id, requested:{mode,snapshot_id}, provenance:{endpoint:
    "/api/v1/workspace",snapshot_id}, response}`（discover 的
    `requested.snapshot_id=null`；此工具无 `limits` 字段），`response` 与对应
    直接 HTTP workspace JSON 逐字段相等，完整保留 `snapshot_id`/`generation`/
    `repositories[]` 的 `name/mount/files/revision/revision_status/
    observed_head/dirty/reason/revision_override/source_revision`、`selection`、
    `source_revision`、`runtime_build`，不删改、不混用来源、不读 live
    Git/文件系统、不发布或写入；legacy manifest 的 unknown/null 原样透传、不
    伪造 commit。discover 结果不缓存为隐式 pin，其他工具缺 pin 仍本地 typed
    400。`discover` 仅表示 operator 配置的单一 loopback backend 已加载快照，
    不是全局项目目录或全部 retained generations。
  - `openxref_file`：必填 `snapshot_id`/`path`，可选 `start_line`、`end_line`
    （0-based；沿用 `/api/v1/file` 默认窗口与 5000 行硬上限）。
  - `openxref_xref`：必填 `snapshot_id`/`path`/`line`（0-based）/`character`
    （0-based UTF-16），可选 `origin`；沿用 `/api/v1/xref` 的 targets/locations/
    definitions/evidence/candidates 语义与限额。
  - `openxref_refs`：必填 `snapshot_id`/`symbol_id`，可选 `limit`、`offset`、
    `cursor`、`origin`，以及 #148 新增可选字面 `exact_path`，原样传给
    `GET /api/v1/refs` 并只返回**一页**；不自动跨代换 pin、不聚合拉取所有页。
    - **旧协议兼容**：缺 `exact_path`（或旧客户端不发送该字段）时完全保持旧
      query（含 `offset`）、旧 v1 cursor 与旧 `requested` 五字段（不含
      `exact_path`）、旧 `limits`（不含 `terminal`）及旧 `response` 语义；未知
      字段仍本地 typed `400 bad_request`，不接受额外 URL。
    - **exact_path 新模式**：仅当 `exact_path` 字段存在且为 JSON 字符串时启用；
      `null`/数字/bool/数组/对象一律本地 typed `400 bad_request`（不静默当缺失
      回落旧模式）。路径是字面 UTF-8 规范化索引内相对路径，遵循 #143 HTTP/库
      现有严格校验（非空、≤4096 UTF-8 字节、`/` 分隔、拒绝 control/NUL/
      反斜杠/冒号/绝对路径/`.`/`..`/空段；CJK、空格、`+`、`%`、NFC/NFD 均是
      普通字符）：适配器**不 trim、不大小写折叠、不做 NFC/NFD 归一化、不做
      percent decode/二次 decode**，只通过 `encode_query` 百分号编码一次；空值/
      超限/结构非法/`exact_path` 非字符串或与 `offset` 同时出现时本地 typed
      `400 bad_request` 且**零后端请求**（错误消息与 HTTP 同契约；HTTP 错误的
      code/status 与直接请求一致）。其他非法参数（如 exact 模式 `limit` 不在
      1..=1000）按薄适配原样发给后端，保留后端 typed `400`、不 clamp、不重试。
    - **单次固定 loopback GET**：每次有效 exact 调用最多一次
      `GET /api/v1/refs?snapshot_id=...&symbol_id=...&[limit=...]&[cursor=...]&[origin=...]&exact_path=...`；
      **不发 `offset`**，不预发/不显式重发、不隐式 fallback 到无筛选引用、
      不自动 repin、不自动分页或重试、不在本地过滤/二次解析；`limit`/`origin`/
      `cursor` 原样转发且各编码一次，返回的 `response` 逐字段保留 HTTP JSON
      （含 `exact_path` echo、`origin`、`limit`、`references` 行级证据字段、
      `next_cursor`、`terminal`/`complete`、`evidence_*`、`partial_reason`、
      `response_bytes`、`work`）。200 响应校验 `exact_path` echo 与请求字面相等、
      `terminal`/`complete` 为一致 boolean，否则 typed `internal`。
    - **cursor 隔离**：exact 模式使用 HTTP v2 exact_path cursor（绑定 snapshot/
      symbol/origin/exact_path 与最后坐标）；旧 v1 cursor 传入 exact 模式与
      exact v2 cursor 传入旧模式均原样保留后端 typed `400 bad_request`；跨代/
      跨 path/跨 origin/跨 symbol 同样 typed 拒绝（跨代为 `409 snapshot_mismatch`，
      其余 `400 bad_request`），无隐式重发/repin/fallback。
    - **错误/不可用**：错 pin 原样保留 `409 snapshot_mismatch` + re-pin hint；
      capability 不支持或旧索引缺 materialized posting 表/marker 时原样保留
      `409 refs_exact_path_unavailable`（含 rebuild fresh snapshot 指引，绝
      不误报 snapshot_mismatch、绝不返回空成功、不隐式重建/写入/回退）；未过滤
      旧查询在该旧索引场景仍保持原有 bounded fallback。
    - **结构化结果**：`provenance={endpoint:"/api/v1/refs",snapshot_id}`，旧模式
      `requested`/`limits` 形状不变；exact 模式 `requested` 额外保留原始
      `exact_path` 字面值与 `offset:null`，`limits` 额外保留布尔 `terminal`
      （=`complete`；`truncated=!complete`、`next_offset:null`），并继续保真
      映射 `returned_references`/`next_cursor`/`evidence_complete`/
      `evidence_budget_reached`/`partial_reason`。exact 模式的
      `terminal`/`complete` 只描述 occurrence 枚举与响应字节预算终止，
      `evidence_complete` 只描述本次实际返回行的证据完整性；per-row
      `evidence_partial`/`origins_truncated`/`untargeted_origins_truncated` 与
      page budget（`evidence_budget_reached=true` + `terminal=false` +
      `next_cursor`）不可混淆。
    - 工具 schema：保留既有工具与 `openxref_refs` required
      `["snapshot_id","symbol_id"]`/`additionalProperties=false`；新增可选
      `exact_path`（`type:string,minLength:1,maxLength:4096`）并在 description
      明示字面/不归一化/单 GET/无 offset/terminal 与 evidence 区别/typed 409
      不可用；旧字段描述兼容更新。
    - #148 测试：`crates/xref-cli/tests/refs_exact_path_serve.rs` 新增真实
      Git A/B + 两 origin SCIP + 真实 TCP `xref serve` + 真实 `xref mcp`
      stdio + recording proxy 精确请求捕获：同 symbol 同前缀不同文件
      `src/pair.c` vs `src/pair.c.extra.c`、空格/`+`/`%`/CJK、可移植分目录
      NFC/NFD 正例与归一化/大小写/前缀/前导空格反例、default/显式 ctx-a/
      ctx-b/L1 fallback、>200 两页（205 行 limit=200 page1 200 + page2 5，
      无漏重 terminal/complete）、真实 partial（terminal=true 且
      evidence_complete=false/row evidence_partial）、空终端，逐字段与同 pin
      真实 HTTP oracle 对拍且每次捕获单 GET 精确 path/origin/pin/cursor、
      无 offset/预发；负控缺 pin、错 pin、跨代/跨 path/跨 origin/跨 symbol
      cursor、v1/v2 cursor 双向互换、空/null/非字符串/超 4096/4096 边界/
      结构非法/`offset` 冲突/未知字段本地零请求或后端 typed 错误、limit 0/
      1001 strict typed 400、旧格式缺 origin posting 表 typed 409 且无隐式重建、
      旧模式真实续页与旧 `requested`/`limits` 形状保持不变。
      `tools/verify_mcp_sdk_interop.py` 仅补必要兼容断言（schema 新字段）与
      一个官方 MCP Python SDK 1.27.0 真实 `call_tool` exact_path 正例（直接
      HTTP oracle 对拍、单请求、无 offset），不重做 #138 测试框架。
  - `openxref_relationships`：必填 `snapshot_id`/`symbol_id`/`direction`
    （`incoming`/`outgoing`），可选 `origin`、`limit`（默认 20、硬上限 100；
    `0`/`>100` 由后端返回 typed `400 bad_request`，不 clamp）；原样转发
    `GET /api/v1/relationships` 并只返回一页单跳存储关系证据。
    `structuredContent.requested` 保留 `symbol_id`/`direction`/`origin`/`limit`
    （未提供为 null），`provenance={endpoint:"/api/v1/relationships",snapshot_id}`，
    `limits={truncated, complete=!truncated, returned_edges}`，`response` 与同 pin
    HTTP JSON 逐字段相等（保留 `edges[]` 顺序、`relationship_id`、`origin`、
    producer raw spelling `source_symbol`/`target_symbol`、`source_symbol_id`/
    `target_symbol_id`、`source_file_id`（必填非 null i64）/`source_file`
    （可为 null，null 原样保留）、四个 SCIP flags 与 `truncated`）。空结果是
    `edges=[]`+`truncated=false` 的 confirmed
    empty；`truncated=true` 不冒充全量；不推断 callers/callees/动态分派/span、
    不做跨 origin 合并、图遍历或分页。错误保留后端 typed envelope：未知 handle
    `404 not_found`、非法 direction/limit `400 bad_request`、错 pin `409
    snapshot_mismatch`、旧 format-22 缺 origin 复合索引且带 `origin` 时 `409
    relationship_origin_index_missing`（不返回空成功、不静默慢回落；不带 origin
    的查询仍可用）。
  - `openxref_search`（#133）：显式固定快照全文搜索，必填非空 `snapshot_id`
    与原样字符串 `q`，可选 `limit`（JSON Schema `1..=200`、`default=100`）与
    `offset`（`0..=10000`、`default=0`）。只薄映射一次固定 loopback
    `GET /api/v1/search?snapshot_id=...&q=...`（可选 `limit`/`offset`），每个
    参数百分号编码一次（`+`→`%2B`、空格 `%20`、`%`→`%25`、`&`→`%26`、
    Unicode/emoji UTF-8 百分号）；`q` 不 trim、不解释、不展开、不改写，既有
    substring/phrase/regex/`case:`/`file:`/`lang:`/`path:` 查询语法与过滤全部
    原样交给后端。缺省不发送 `limit`/`offset`，复用 HTTP 默认 100/0；`limit`
    0/>200 在本地返回 typed `400 bad_request`（不 clamp）；`offset>10000` 原样
    发给 HTTP 并透传后端 typed `400`。不隐式补 pin、不自动翻页（只由调用方使用
    响应 `next_offset` 显式传 `offset` 续页）、不自动 retry/换代、不承诺深页
    效率或跨代 cursor。200 响应校验 `snapshot_id`、`hits[]`、`complete`、
    `truncated`、`next_offset`（null 或数字）、`candidate_files`、
    `scanned_files`、`full_scan`；`response` 与同 pin 直接 HTTP JSON 逐字段
    相等（hits 顺序、text、byte/UTF-16 range/highlight、candidate/scanned/
    full_scan、complete/truncated/next_offset），`structuredContent.limits=
    {complete,truncated,returned_hits,next_offset,candidate_files,scanned_files,
    full_scan}`。`complete=false && next_offset=null`（如每文件 500 条硬上限/
    offset 上限）保留为不完整结果，不冒充空无命中；真正 0 hit 是 `hits=[]`+
    `complete=true`+`truncated=false`+`next_offset=null`。504
    `search_deadline_exceeded`、503 `busy`（retryable=true）和其他 typed HTTP
    错误原样 `isError:true` 透传、不转空成功、不自行重试；200 错 pin 按
    `snapshot_mismatch`(409) 拒绝。
  - `openxref_search` 显式 mount 全文搜索与 scope 证据验证（#310，仅扩展现有
    MCP 工具，不新增工具/endpoint/capability/evaluator、不扩展 context/Web/CLI
    或授权/部署/federation/Android17，27 工具原顺序不变）：新增 omitted-only
    JSON 字符串可选 `mount`（`#[serde(default, deserialize_with=
    "deserialize_present_value")]`，工具 schema 仅增 `mount:{"type":"string"}`
    且无 minLength/maxLength，`required` 仍为 `["snapshot_id","q"]`、
    `additionalProperties=false`、`idempotentHint=true`）。省略 `mount` 时既有
    args/request/structuredContent/response/limits/schema、本地 limit
    1..=200 校验、offset/typed error/pin/legacy SDK/bench 兼容完全不变，且
    `requested`/`provenance`/`limits`/`response` 不出现任何 `mount` 字段。显式
    提供 `mount` 时仅接受 JSON string：null/number/bool/array/object 在本地
    typed `400 bad_request` 且零后端 GET；字符串不做 trim、Unicode NFC/NFD
    规范化、大小写折叠或二次解码，空串/未知/非规范字符串均为结构合法 selector，
    原样一次编码转发给 #309 HTTP 后端由其返回 typed 400/404/409；精确保留
    既有非空 pin（`snapshot_id` 空白仍本地 400）与 q/limit/offset 规则（limit
    0/>200 仍本地 400；offset>10000 原样转发保持 HTTP 优先级）。存在 `mount`
    时恰发一次固定 loopback `GET /api/v1/search`，query 顺序为
    `snapshot_id,q[,limit][,offset],mount,scope_evidence=1`（省略的 limit/offset
    保持缺省以复用 HTTP 默认 100/0；各值一次编码保留空格 `%20`、`+`→`%2B`、
    `%`→`%25`、Unicode/emoji UTF-8），无 workspace/capability/catalog 预检、无
    retry、无未筛选 fallback、无自动翻页/自动切代；后续页由调用方显式使用同一
    pin+mount+offset 再次调用。后端 typed 400/404/409/504/503 原样透传并保持
    HTTP 复合优先级（如 offset>10000 先于 selector 400、错 pin+合法 scope+
    offset>10000 为 409；本地不重排，除既有 limit 1..=200 本地校验）。scoped
    200 成功响应 fail-closed 校验 #309 闭集 9 字段
    `snapshot_id/mount/hits/next_offset/complete/truncated/candidate_files/
    scanned_files/full_scan`：先匹配 `snapshot_id`（200 错 pin 保持 409
    `snapshot_mismatch` 优先），`mount` 必须是非空、无前导 `/`、无反斜杠/冒号/
    控制字符、无空/dot/dotdot 段、<=4096 UTF-8 bytes 的规范 workspace-relative
    mount identity 且与请求原始字面 `mount` 字节相等（evaluator-resolved
    canonical 证据，不是信任请求回显；缺失/错类型/null/非规范/不等均 typed
    `500 internal` 且不泄露私有路径或配置）；`hits` 为数组、每 hit 闭集 11
    字段 `path/kind/text/start_byte/end_byte/start_line/start_character/
    end_line/end_character/highlight_start/highlight_end`（`path/kind/text`
    string，6 个坐标非负整数，两个 highlight 非负整数或 null），每 `path` 必须
    在已解析 mount 下且位于 `/` 段边界（`path==mount` 或去掉 `mount` 后以 `/`
    开头：mount `a` 拒绝邻居 `a2/...`，但允许嵌套 `a/tools/...`）；显式说明
    薄适配器无 catalog，除该段边界外不独立证明最长 mount ownership（如
    `a/tools` 与 `a` 的最终归属由真实 evaluator/Git oracle 验证），也不对 hits
    做 post-filter；`hits.len() <= args.limit.unwrap_or(100)`；`complete=true`
    要求 `truncated=false && next_offset=null`，`truncated=true` 要求
    `complete=false`，数字 `next_offset` 要求 `complete=false`、<=10000、等于
    `requested_offset + hits.len()` 且不得出现在空 hits；允许
    `complete=false && next_offset=null`（如每文件 500 条硬上限/offset 上限）
    不误拒；`candidate_files`/`scanned_files` 为非负 exact 整数、
    `scanned_files<=candidate_files`、非空 hits 要求 `scanned_files>0`，
    `full_scan` 为 boolean；不发明其他约束。旧 8 字段响应（含空命中旧响应）/
    缺字段/额外字段/畸形 scoped shape 一律 typed `internal`，绝不降级成功。
    scoped `structuredContent` 保留既有 wrapper、`limits` 与 `response`（与同
    pin 直接 HTTP scoped 9 字段 JSON 逐字段相等），仅在显式 mount 时新增
    `requested.mount`（请求原始字面 selector）与 `provenance.mount`（响应中
    evaluator-resolved canonical mount 证据）；unscoped wrapper/response 逐字段
    不变。测试：`crates/xref-cli/tests/mcp_stdio.rs` 受控 mock 覆盖 unscoped
    不变、scoped query 顺序/一次编码（Unicode/空格/+/%2B/NFC/NFD）与省略
    limit/offset 缺省、本地结构 mount 400 零 GET、空/未知/非规范 selector 原样
    转发一次及后端 typed 400/404/409/504/503 透传、200 错 pin 409 优先、旧
    8 字段响应（含旧服务忽略 mount 返回未筛选旧 8 字段；受控旧 shape mock，
    非旧二进制伪证据）typed internal、mount
    缺失/错/ null/非规范（含旧空命中响应）、hit/顶层闭集与类型、跨段邻居 path
    拒绝与嵌套 path 允许、limit/complete/truncated/next_offset/scanned/candidate
    矛盾拒绝及 complete=false+next_offset=null 合法、空 hits 仍要求证据；
    `crates/xref-cli/tests/mcp_search_mount_serve.rs` 真实 `.repo` 多 mount Git
    A/B（父 `a`、嵌套 `a/tools`、邻居 `a2`、同名 project、子集索引、NFC/NFD/
    空格/`+`/`%2B` mount、live dirty 隔离、raw Git blob UTF-16 oracle、全局
    top-K 被其他 mount 占满时 scoped K、page1/page2 同 pin/mount/offset、
    global unscoped offset=100 空尾保持旧 8 字段与 selected scoped offset=100/
    10000 空尾仍带 mount 证据、短字面 full scan/regex/no-hit/partial
    合法、逐字段直连 HTTP scoped 9 字段对拍、未知/未选中/legacy 无 catalog/
    错 pin/非法 selector typed 错误、compound offset>10000 先于 selector 与错
    pin 优先顺序）；真实旧二进制从安全脱敏历史直接父提交 `fb7aaef` clean
    checkout 重建并实跑：真实固定 Git 多 mount 上同 pin/mount 的
    `scope_evidence=1` 旧进程按 #273 selector 筛选并返回旧 8 字段（正常命中
    1 条与空尾页 hits=[] 均无 `mount`，不能通过新 scoped schema），新 MCP 对
    两者均恰一 GET 后 typed `internal`、零 fallback；受控 mock 另区分旧服务
    忽略 mount 返回未筛选旧 8 字段与旧版正确筛选但缺 evidence。`tools/
    verify_mcp_sdk_interop.py` 更新 schema 校验并新增真实多 mount server 的
    `search_mount` 与 `search_mount_local_validation_and_typed_errors` SDK
    检查及 proxy 计数（checks 121→123，A/B proxy 计数不变）。
  - `openxref_search_ast`（#245）：薄映射既有 opt-in 文本/路径 AST keyset
    搜索 `GET /api/v1/search/ast`（#59/#71/#243），只读固定快照；不引入本地
    AST parser/evaluator/planner/cursor 实现、自动翻页、retry/re-pin、discovery
    或 fallback。严格闭集 args：required 非空显式 raw `snapshot_id`（空/纯空白/
    缺/错类型本地 typed 400 零后端请求；非空 padded/wrong pin 原样不 trim，
    由后端精确比较返回 409 `snapshot_mismatch`）、required byte-for-byte 原样
    `q` String（不 trim/不解析/不重写、不受传统全文 search 4096-byte 上限或
    offset 影响），可选严格无符号整数 `limit` 1..=500（省略不发送该参数，
    复用 HTTP 默认 500；0/负数/越界/浮点/字符串/bool/null 本地 typed 400 零
    后端请求，不 clamp），可选 opaque `cursor` String（原样不 trim/decode/
    parse/本地 cap；空/畸形/版本不支持/错 pin/query/plan cursor 均透传 HTTP
    由后端返回 typed 400/409；后端 decoder 256 KiB 是 decoder 限制而非 encoder
    上限）。未知字段（repo/root/commit/origin/offset/任意 URL 等）与必要本地
    shape/limit 校验均零 backend call；每次结构合法调用恰发一次固定 loopback
    GET，`q`/cursor 各 percent/form 编码一次。200 成功响应必须校验 #243 闭集
    11 字段
    `snapshot_id/files/next_cursor/partial/exhausted/complete/truncated/partial_reason/candidate_files/scanned_files/full_scan`：
    固定 pin 回显、files 按 path UTF-8 字节严格升序唯一、每 file 闭集
    `{path,hits}`、hits 按 `(start_byte,end_byte)` 严格升序去重且每 hit 闭集
    6 字段半开 0-based UTF-8 byte/UTF-16 position、`start_byte<end_byte`、
    UTF-16 起止严格递增、同文件共享 byte endpoint 坐标一致及局部可实现的
    UTF-8/UTF-16 相邻步长约束；flags 精确耦合（`partial == next_cursor非null`、
    `complete == !truncated && !partial`、`exhausted` 与 budget reason/
    `full_scan=true`/`truncated=true`、`truncated == partial_reason非null`、
    scan cap reason 要求 `scanned_files==10000 && partial=true`）、严格非负
    u64 counts、`scanned_files<=10000` 且 `<=candidate_files`、file rows
    `<=scanned_files`、每页 item（每 hit 或 hits=[] file row 各计 1）`<=`
    有效 limit（默认/max 500）；这些检查不重算 AST evaluator、不读隐藏内容、
    不认证 opaque cursor 内部/历史完整性。200 错 pin 或畸形/开放 shape 返回
    typed `409 snapshot_mismatch`（带 re-pin hint）或 `500 internal`，绝不把
    partial/incomplete 压平成 complete 或空成功。结构化结果复用既有 MCP 包络：
    `structuredContent = {snapshot_id, requested:{q,limit,cursor},
    provenance:{endpoint:"/api/v1/search/ast",snapshot_id},
    limits:{partial,exhausted,complete,truncated,partial_reason,returned_hits,
    next_cursor,candidate_files,scanned_files,full_scan}, response}`（省略参数
    requested 为 null，response 与同 pin 直接 HTTP 11 字段 JSON 逐字段相等，
    text JSON == structuredContent）；后端 typed 400/409/503/504/414/32 MiB
    transport 上限等错误原样 `isError:true` 透传、无自动重试。真实临时 Git
    A/B（B CURRENT、A 显式 `--snapshot`、live HEAD D+dirty/untracked 不影响
    A/B）与 raw `git ls-tree`/`cat-file blob` UTF-8/UTF-16 oracle、真重叠
    `aa OR aaa` `[6,8)`/`[6,9)`/`[8,10)`/`[9,12)`/`[10,12)`、emoji/CJK/CRLF/
    no-EOL/多行、AND/OR/NOT/path-only hits=[]、等价空白 q、`+`/`%2B` literal、
    >500 hits 跨页改 limit 1→2→500→500 真实 opaque cursor 无漏重、直接 HTTP
    全字段对拍、真实错误与 emitted cursor 错 pin/query/plan（受控低预算 router）在
    `crates/xref-cli/tests/mcp_search_ast_serve.rs`；明确标注的受控 mock TCP
    backend 覆盖本地结构/类型/范围/未知字段零请求、特殊 q/cursor 一次编码、
    空 q/空 cursor 透传、504 deadline/503 busy/414/transport/32 MiB cap/
    typed cursor_query_mismatch/cursor_plan_mismatch/unsupported 与畸形 200
    shape fail-closed，不伪称真实 Git；官方 MCP Python SDK 1.27.0 真 stdio
    discovery/调用/续页/错 pin/退出检查扩展 `tools/verify_mcp_sdk_interop.py`。
  - `openxref_include`（#247）：薄映射既有 `GET /api/v1/include`（#209），
    只读固定快照 include/import 候选解析；不引入本地 resolver/compiler/磁盘
    路径查找、自动文件读取、discovery、fallback、retry 或换代。严格闭集
    schema：required 非空显式 raw `snapshot_id`（空/纯空白/缺/错类型本地
    typed 400 零后端请求；非空 padded/wrong pin 不 trim、由后端精确比较返回
    409 `snapshot_mismatch`）、required opaque `path` String、required opaque
    `target` String（合法空值/CR/LF/UTF-8 原样保留透传并回显；不凭 builder
    习惯另加限制），可选严格整数 `line` 0..=4294967295（0-based；省略为
    heuristic lookup 且不校验 occurrence；null/布尔/浮点/负值/字符串/溢出
    本地 typed 400 零请求），可选 boolean `quoted`（省略不发送该参数使 HTTP
    default false 生效；非布尔包括 null 本地 400）；schema `required=
    ["snapshot_id","path","target"]`、`additionalProperties=false`、`path/
    target` 无 minLength/maxLength、`line type=integer minimum=0 maximum=4294967295`、
    `quoted type=boolean default=false`。不接受 `origin`/`offset`/`cursor`/
    `limit`/`repo`/`root`/`commit`/任意 URL 等字段。每次结构合法调用恰发一次
    loopback GET `/api/v1/include`，各参数一次 percent/form 编码，保留 `+`
    (`%2B`)、字面 `%2B` (`%252B`)、空格(`%20`)、NFC/NFD、反斜杠与 CR/LF；
    本地非法 args 零 backend request；404/409/400/503/500 与 transport 错误
    保留既有 typed MCP envelope 与 `_meta.http_status`。200 响应校验必要
    shape/literal echo（snapshot/path/target/line）与可证耦合：仅正常闭集
    7 字段 `snapshot_id/path/line/target/truncated/status/targets`，或仅
    invalid occurrence 额外固定 `reason="no indexed include occurrence at
    this line"` 且 `line` 非 null（必须与请求一致）、`status=unresolved`、
    `truncated=false`、`targets=[]`；正常 heuristic/resolver unresolved 无
    `reason`。targets entry 闭集 `{path,line=0,character=0}`、按 path UTF-8
    字节严格升序且唯一、cap 64；0 unresolved/false、1 resolved/false、
    2..=64 ambiguous、`truncated=true` 仅允许恰 64 项且 ambiguous，64 项
    `truncated=false` 合法；不发明编译器语义或猜测缺失候选。完整保留 #209
    成功 payload 为 `structuredContent` 与 `response`（无额外 wrapper 字段；
    text JSON == structuredContent），ambiguous/unresolved/invalid occurrence
    均为正常数据（`isError:false`）；200 错 pin 返回 typed 409
    `snapshot_mismatch`（带 re-pin hint），畸形/开放 shape、错 literal echo 或
    错误 status/count/truncated 耦合返回 typed 500 `internal`。真实临时 Git
    A/B（B CURRENT、A 显式 `--snapshot`、live dirty/untracked 排除、显式固定
    pin 不泄漏）、独立 SQLite includes/files + raw Git blob oracle、C/C++
    indexed occurrence、line/target/quoted mismatch vs omitted heuristic、
    qualified relative/suffix、unqualified basename、同名候选增删、无/1/多/
    64/65（含 64 不截断/65 截断）、Case 保留、target backslash、Java/Kotlin
    dotted heuristic（Kotlin 无 indexed occurrence 诚实返回 invalid reason）、
    中文/空格/相邻 `+`/`%2B`/NFC/NFD/空 target/CR/LF、显式 candidate path 再
    调 `openxref_file` 与 raw blob 对拍、直接 HTTP 全字段对拍及只读指纹在
    `crates/xref-cli/tests/mcp_include_serve.rs`；其中明确标注的受控 mock TCP
    backend 覆盖本地结构/类型/范围/未知字段零请求、特殊编码一次、行 4294967295/
    错误 pin/类型/truncated/targets/order/reason 等畸形 200 fail-closed、
    400/404/409/503/500 与 transport/32 MiB 上限无自动重试；官方 MCP Python
    SDK 1.27.0 真 stdio discovery/调用/错 pin/缺 pin/退出检查扩展
    `tools/verify_mcp_sdk_interop.py`。
  - `openxref_file_symbols`（#249）：薄映射既有 `GET /api/v1/file/symbols`
    （#213），只读固定快照单文件符号大纲；不引入本地 outline/源码恢复/
    source-file 读取、discovery、fallback、retry 或换代。严格闭集 schema：
    required 显式 raw 非空 `snapshot_id`（空/纯空白/缺/错类型本地 typed 400
    零请求；非空 padded/wrong pin 不 trim 由后端精确比较 409）、required
    literal opaque `path` String（空/CR/LF/UTF-8 合法透传一次；无 builder
    限制），optional 严格 JSON unsigned integer `limit` 0..=18446744073709551615
    （64-bit 合同；省略不发送使 HTTP default 500 生效；HTTP 端 clamp1..2000
    即 0->1、>2000->2000，本地不误设正整数上限 2000；null/bool/float/string/
    negative/overflow 本地 400），independent optional boolean
    `include_variables`/`include_fields`（省略不发送使 HTTP default false
    生效；非布尔含 null 本地 400）；不接受 origin/repo/root/commit/offset/
    cursor/URL/额外字段。每次合法调用恰一次 GET `/api/v1/file/symbols`，各参数
    一次 percent/form 编码保留 `+`/字面 `%2B`/空格/NFC/NFD/Unicode；本地非法
    args 零请求；400/404/409/503/500/transport 原样 typed envelope 无自动
    discovery/file/retry。200 响应 fail-closed 校验 #213 闭集 4 字段
    `snapshot_id,path,symbols,truncated` 与每 symbol 闭集 9 字段
    `symbol_id`(i64)/`name`/`kind`/`start_byte`/`end_byte`/`start_line`/
    `start_character`/`end_line`/`end_character`(u32)：保留重复 symbol_id、
    重复相同位置对象与原始顺序，不排序/去重/新增 name/kind 非空/end>=start
    或 byte-文本长度假设；仅校验可证 tuple shape/type/range、请求过滤耦合
    （include_variables/include_fields 为 false/省略时仅拒精确
    kind=variable/field，allow true 与未知/空 kind 放行）、本地可证端点
    可行性（u32 byte 输入下每端 u64 `line+character<=byte` 无 #243 u64 输入
    饱和 reset 例外；同 byte 必同坐标，按字节升序坐标不逆行且 reverse
    range 仅比较低字节端<=高字节端）与 requested_limit/truncated/长度耦合
    （default 500、clamp1..2000，
    truncated=true 必非空且恰 effective_limit 项，truncated=false 至多
    effective_limit，静态 maxItems 2000），不凭空恢复 source。完整 HTTP
    闭集 payload 直接作为 `structuredContent` 与 `response`（无额外 wrapper，
    text JSON == structuredContent）；200 错 pin 返回 typed 409
    `snapshot_mismatch`（带 re-pin hint），畸形 shape/错 echo/非法数值/截断
    耦合返回 typed 500 `internal`。真实临时 Git A/B（A 显式固定 while
    CURRENT=B/live dirty 排除）、独立 SQLite `symbols`/`symbol_locations`/
    raw Git blob UTF-16 oracle、C/C++/Java 四组合 filter、真实 declaration+
    definition 同 symbol_id 多位置与注入重复相同位置行、2005 符号文件
    limit 0/缺省/1/2/500/2000/2001/5000/u64::MAX、emoji/CRLF/char-boundary/
    u32::MAX/逆范围 loadable metadata、特殊 `+`/`%2B`/空格/Unicode 与分目录
    NFC/NFD 路径、错/ padded pin、错 literal path 404、非法 args 零请求、
    只读指纹在 `crates/xref-cli/tests/mcp_file_symbols_serve.rs`（其中明确
    标注的受控 mock TCP backend 覆盖编码/类型/越界 i64/u32/max长度/错 echo/
    截断耦合/畸形 shape fail-closed、typed 错误与 32 MiB 上限无重试）；
    官方 MCP Python SDK 1.27.0 真 stdio discovery/调用/错 pin/缺 pin 扩展
    `tools/verify_mcp_sdk_interop.py`。
  - `openxref_symbols_substring`（#251）：第 21 个只读本地 MCP 工具，薄映射既有
    显式 opt-in `GET /api/v1/symbols/name-substring`（#237/#230），不修改生产
    HTTP/SQL/索引、旧 20 工具或 context、默认 serve/Web/remote transport。
    严格闭集 schema：required 显式 raw 非空 `snapshot_id`（空/纯空白/缺/错类型
    本地 typed 400 零后端请求；非空 padded/wrong pin 原样不 trim），required
    literal UTF-8 `substring` String，optional strict integer `limit`（省略不发送
    使用 HTTP default 20；1..=100 不 clamp；null/bool/float/wrong-type/超 u64
    本地 400；精确 64 位整数包括 0/负数/越界原样一次转发由后端 typed 400）；
    `additionalProperties=false`，不接受 path/origin/offset/cursor/repo/root/
    commit/URL 等字段。每次结构合法调用恰一次 loopback GET，各参数一次
    percent/form 编码（保留字面 `+`/`%2B`/`%25`/空格/NFC/NFD/大小写/`*`/`_`）；
    无 capability 预检、自动 enable/retry/fallback/auto-paging/自动选择候选/
    位置或源码读取，typed 409 `symbol_name_substring_unavailable`（默认未启用）
    与后端 400/409/503/500/transport 原样保留；无自动后续读取。200 响应
    fail-closed 校验 #237 闭集五字段 `snapshot_id/substring/limit/entries/outcome`
    与每项闭集六字段 `symbol_id(i64)/name/scheme/kind/lang/container(string|null)`：
    安全 snapshot echo 与 pin 一致（200 错 pin 本地 typed 409 `snapshot_mismatch`
    + re-pin hint）、substring 非空无 NUL <=4096 bytes 且字面回显一致、limit
    等于有效请求、outcome ∈ complete/truncated/budget_exhausted、entries 按
    `(name UTF-8 bytes, symbol_id)` 严格升序且 symbol_id 唯一、每项 name 字面
    包含 substring、len<=limit、truncated 必恰为 limit；保留同名异 ID、
    orphan/external/no-location 与 container null，不添加 total/cursor/work/
    location，不把 source-dependent completeness/4096 budget 伪装为 payload
    可证；`structuredContent` 直接等于闭集响应（无 wrapper，text JSON 相等）。
    真实 Git A/B/C + SQLite 受控 metadata oracle（4095/4096/4097、稀疏/零命中/
    早期 K+1、三态、literal encoding/4096/4097 bytes、K1/20/100、错误 pin、
    跨代同名异 ID、dirty 排除、enabled/disabled 真实 TCP/stdio、对拍 HTTP bytes
    与恰一 GET/本地非法零请求）在 `crates/xref-cli/tests/mcp_symbols_substring_serve.rs`；
    官方 SDK 1.27.0 真实 workflow
    `openxref_symbols_substring → 显式选择 symbol_id → openxref_symbols_location
    → openxref_file/openxref_refs`（不自动选候选、每步独立 pin）及负例扩展
    `tools/verify_mcp_sdk_interop.py`；历史 report verifier 按精确已知 SHA 保留
    10/18/19/20-tool 档位；#253 起继续保留 21-tool 档位（精确集合含 b53e0c8、
    00fce2e、b6c4160、39ea334、c68ce93），并保留 #253 22-tool 历史档位
    （e3ce794/8f05066/c6c61f8）；#296 精确 24-tool 历史档位保留（`d95eb82`/
    `5b73ce6`）；#297/#298 精确 25-tool 历史档位保留（`34fa165`/`b609eff`）；
    #299/#300 精确 26-tool 历史档位保留（`1a8b94c`/`63cf5f0`）；#301..#315
    精确 27-tool 历史档位保留（含 `0f56d27`/`3443b9d`，完整集合在 verifier）；
    #316..#319 精确 28-tool 历史档位保留（11 个 commit，完整集合在 verifier）；
    当前 clean binary 为二十九工具（含 `openxref_symbols_prefix_pages`、
    `openxref_search_literal`、`openxref_symbol_details`、
    `openxref_relationship_neighborhood`、`openxref_mount_file_diff`、
    `openxref_mount_file_blame`、`openxref_mount_file_history`），未知/混合/
    重复/负控仍拒绝。
  - `openxref_files_basename`（#253）：第 22 个只读本地 MCP 工具，薄映射既有
    `GET /api/v1/files/basename`（#229/#87），不修改生产 HTTP/SQL/索引、旧 21
    工具或 context、默认 serve/Web/retained/remote transport，不做自动分页/
    自动选路径/隐式 location/source 读取。严格闭集 schema：required 显式 raw
    非空 `snapshot_id`（空/纯空白/缺/错类型本地 typed 400 零后端请求；非空
    padded/wrong pin 原样不 trim），required literal UTF-8 `basename` String
    （缺/null/错类型本地 400；空/NUL/slash/backslash/超 4096 UTF-8 bytes 由
    #229 后端判定并保持 pin 优先），optional strict exact 64-bit integer
    `limit`（省略不发送使用 HTTP default 20；1..=100 不 clamp；null/bool/float/
    string/overflow 本地 400 零请求；可精确表示的 0/负数/越界 64-bit 整数一次
    原样转发由后端 typed 400）。`additionalProperties=false`，不接受 path/
    prefix/offset/cursor/repo/root/commit/URL 等字段；每次结构合法调用恰一次
    loopback GET，各参数一次 percent/form 编码（保留字面 `+`/`%2B`/`%25`/空格/
    NFC/NFD/大小写/`_`/`*`）；无 capability 预检、retry/fallback/auto-repin。
    200 响应对拍 #229 闭集五字段 `snapshot_id/basename/limit/files/truncated`
    与 files 四字段 `path/lang/size/mtime`：size 为存储 u64（0..=u64::MAX）、
    mtime 为 signed i64（不臆造非空/正数/时间意义），opaque path 可为重复/
    非规范化/含 NUL/CRLF，不要求 unique 或额外长度/控制符限制；只校验最后 `/`
    段与 literal basename 逐字节相等、完整 path UTF-8 bytes 非降序（相等 path
    按隐藏 file id 次序，不 dedup；#229 五行同 path 夹具 K4=true/4 行、K5/100=
    false/5 行及三条相同四字段投影均原样保留）、len<=effective K、truncated=
    true⇒len=K（exact K 可 true/false；真实 K+1 由独立 SQLite `(path bytes,id)`
    oracle + raw Git ls-tree/blob 验证）、精确 echo/pin/limit，以及闭集 shape/
    type/非降序/末段 basename/echo/pin/limit/truncated 耦合 fail-closed 校验；
    200 错 pin 本地 typed 409 `snapshot_mismatch` + re-pin hint，其余局部可证
    错误 typed internal；无 file_id/total/cursor/complete/work，`structuredContent`
    直接等于闭集响应（text JSON 相等）。真实 Git A/B/C（100/101、邻近非同名、
    大小写/NFC/NFD/字面 `+%_*`/空格、capture vs live dirty size/mtime）与明确
    标注合成注入 SQLite metadata 边界（u64 max/i64 extremes/opaque NUL CRLF/
    4096 bytes/重复同 path 投影）测试在
    `crates/xref-cli/tests/mcp_files_basename_serve.rs`（真实 TCP/stdio 对拍、
    恰一 GET/本地非法零请求、typed 错误无重试、错 pin 优先、K1/20/99/100、
    K/K+1/nohit、无自动选择路径与 mock 全量 malformed 负控）；官方 SDK 1.27.0
    真实 22 工具 workflow `openxref_files_basename → 用户显式选择返回 path →
    openxref_file`（每步独立 pin、无隐藏请求）及负例扩展
    `tools/verify_mcp_sdk_interop.py`。
  - `openxref_files_basename` 显式 mount 扩展（#303，父 #33/#38/#42，依赖
    #278 库 / #300 scoped HTTP）：仅扩展现有第 22 个只读 MCP 工具，不新增
    tool（仍 27）、能力 key、生产 HTTP/库/索引/CLI/Web/context，历史 22–27
    tool 档位保留。closed schema 新增 optional literal string `mount`
    （仅 `"type":"string"`，无 minLength/maxLength）：present null/boolean/
    number/array/object、未知字段与结构错误本地 typed 400 `bad_request`
    零后端请求；任何 string（含空/NUL/Unicode/空格/`+`/`%`/超长）原样一次
    percent/form 编码，按 `snapshot_id, basename, optional limit, optional
    mount` 顺序恰一次 GET `/api/v1/files/basename`，不 trim/casefold/NFC
    归一化；空/非法/未知/未捕获 selector、K 范围与错 pin 优先等业务语义交由
    #300 后端（无 capability preflight、workspace/catalog 发现、额外请求、
    retry/re-pin/分页/fallback/后置 global K 过滤/自动选路径/内容读取）。
    无 mount 时原五字段 schema/GET/validator/排序/错误完全兼容；显式 mount
    时返回 #300 闭集七字段 `snapshot_id/mount/basename/limit/files/truncated/
    work`（files 四字段闭集，允许合法相等/重复行不去重），fail-closed 校验
    安全 pin echo、canonical literal mount echo、basename/limit echo、files
    非降序完整 path UTF-8 bytes、末段 literal basename、segment-boundary
    mount 前缀 scope（`path == mount` 或 `mount + "/"`）、len/truncated
    耦合，以及闭集 8 字段工作计数（`algorithm=sorted_basename_mount_bucket_
    lookup`、正整数 `selector_validation_probes`、`mount_scope_lookups=1`、
    `bucket_lookups=1`、`ownership_checks=0`、`path_comparisons=0`、
    `candidate_entries_accessed == truncated ? limit+1 : entries_returned
    且 <= limit+1`、`entries_returned==len(files)`）；无 file_id/total/cursor/
    complete。薄 adapter 无 catalog，不声称独立证明 longest-prefix catalog
    ownership 或精确 probe 数，只用真实固定 Git/catalog 夹具对拍证明且不增加
    请求。200 错 pin 本地 typed 409 `snapshot_mismatch` + re-pin hint；畸形/
    echo 矛盾/计数不符/显式 mount 收到旧 server unscoped 五字段 200 均 fail-
    closed typed `internal`，绝不冒充 scoped 成功；旧 server strict 400 与
    其他后端 400/404/409/500/503 原样透传并保留 `_meta.http_status`/
    retryability，错误不泄露主机路径/root 映射/Git stderr/私有 env。Rust
    validator 与 Python #300/#229 `check_file_basename_mount_data_semantics`/
    `check_file_basename_data_semantics` 共用
    `tools/fixtures/files-basename-mount-validator-parity.json`（15 正控/61
    负控，覆盖 scoped/unscoped、work/truncation/order/echo/probe 边界与旧
    server 五字段负控）做 parity 断言；真实匿名临时 Git A/B multi-mount
    （同名相邻/父嵌套 `a`/`a/tools`/`a2`、NFC/NFD/空格/`+`/`%` mount、Unicode
    BMP+supplementary、subset selection、raw `git ls-tree -r --long
    --full-tree` path/size oracle、global K 被其他 mount 占满而 scoped 完整
    有界、K/K+1/nohit/default20/max100、旧 pin/dirty C/CURRENT、未知/未捕获/
    legacy/plain/unsupported catalog、空/非法/重复/超长 raw query、旧 server
    五字段 mock、malformed work/order/echo mock、本地非法零 GET/合法恰一 GET、
    虚构作者/邮箱与脱敏断言）在
    `crates/xref-cli/tests/mcp_files_basename_mount_serve.rs`；既有
    `crates/xref-cli/tests/mcp_files_basename_serve.rs` 的无 mount 正控与全部
    既有测试保持兼容。官方锁定 SDK 1.27.0 全流程仍 27 tools、共 116 checks：
    `files_basename_mount` 与
    `files_basename_mount_local_validation_and_typed_errors` 覆盖既有
    `openxref_files_basename` 的 scoped 七字段直连 parity、unscoped 五字段
    正控、mount 一次编码、本地结构 400 零请求、空/非法/未知/错 pin typed
    errors 与受控旧 server 400；不声称 Android17 性能（#280 仍阻断），不扩
    scope 到其他搜索模式。
  - `openxref_symbol_details`（#289）：第 23 个只读本地 MCP 工具，薄映射既有
    `GET /api/v1/symbols/details`（#286/#284），不修改 HTTP/库/索引/授权/
    其他工具。严格闭集 schema：required 显式 raw 非空 `snapshot_id`（缺失/真正空串/
    错类型本地 typed 400 零后端请求；任何非空 raw pin 含纯空白/LF/CR 均按字节原样一次
    编码转发，不 trim、不二次编码：错 pin 由后端返回 409 snapshot_mismatch，
    真实合法的纯空白 generation id 可正常返回 200）、
    required exact signed i64 JSON integer `symbol_id`（float/exponent/string/
    bool/null/array/object/超出 signed i64 本地 400 零请求；可表示整数含 <=0 与
    >2^53 一次原样十进制转发，保留后端 pin-priority 409 与 typed 400），以及
    可选 strict exact 64-bit integer `location_limit`（1..=100，default 20）、
    `max_output_bytes`（1..=262144，default 262144）、`max_source_read_bytes`
    （1..=67108864，default 8388608）；选项省略时不发送以沿用 HTTP 默认，显式值
    一次 percent/form 编码、绝不 clamp/重编码二次；结构非法本地 typed 400 零请求，
    可表示业务范围错误（0/负数/超上限）保留后端 pin 优先与 typed 400。
    `additionalProperties=false`；每次结构合法调用恰一次 `GET /api/v1/symbols/details`，
    无 capability preflight/隐式 pin 填充/自动 re-pin/retry/fallback/自动续页/
    隐式源文件读取/其他 GET。200 响应对拍 #286 闭集 24 字段并**直接作为
    `structuredContent` 与 `response`（无 wrapper，text JSON 相等）**：
    `snapshot_id/symbol_id/scheme/key/raw_symbol/lang/name/kind/container/
    signature/params/scope/origin/confidence/is_local/internal_linkage/locations/
    locations_status/partial/work/output_bytes/location_limit/max_output_bytes/
    max_source_read_bytes`；metadata 可空字段与 partial 保留 null 原值不合成，
    locations 闭集 12 字段保留 raw role/origin/confidence、0-based half-open
    UTF-8 byte offsets、原始 1-based byte line/column（绝不转 UTF-16、不合并/
    推断/重排/去重），`locations_status` 三态不压平；identity echo、role/
    coordinates 算术、partial reasons（`location_limit`/`output_byte_budget`/
    `source_read_budget`/`invalid_location_rows`）、work 计数/algorithm、
    options echo、compact core `output_bytes` 等于独立重算的 17 字段 core bytes
    且等于 `work.output_bytes` 并 `<= max_output_bytes` 均 fail-closed 校验；
    200 错 snapshot_id 返回 typed 409 `snapshot_mismatch` + re-pin hint，
    畸形/额外/缺失字段或耦合不符返回 typed internal；后端 400/404/409/500
    原样透传并带 `_meta.http_status`/retryability，partial 绝不当完整。
    真实 local Git A/B + dirty C、两独立 SCIP origins、HTTP/MCP 逐字段对拍、
    K+1/options/source budget/output-byte typed 500、错 pin/未知 symbol、本地
    0-GET、raw pin 一次编码、mock 畸形响应负控由
    `crates/xref-cli/tests/mcp_symbol_details_serve.rs` 覆盖；官方 SDK 1.27.0
    真实 workflow 与 schema/annotations 校验同步于
    `tools/verify_mcp_sdk_interop.py`；历史 report verifier 保留 22-tool 档位。
  - `openxref_relationship_neighborhood`（#296）：第 24 个只读本地 MCP 工具，薄映射既有
    `GET /api/v1/symbols/relationship-neighborhood`（#293/#282），不改变 HTTP/库/索引/
    授权/旧 23 工具/context/Web/CLI。严格闭集 schema：required 显式 raw 非空
    `snapshot_id`（缺失/真正空串/错类型本地 400 零请求；非空 raw pin 含空白/LF/CR
    一次编码原样转发不 trim/不二次编码，错 pin 由后端 409 snapshot_mismatch）、
    required 严格正 signed i64 JSON integer `symbol_id`（1..=9223372036854775807；
    float/exponent/string/bool/null/array/object/<=0/超 i64 本地 400 零请求，>2^53
    十进制 exact 不经过浮点/舍入）、required 原始非空 `origin`（不 trim/大小写/Unicode
    归一化，一次编码；未知非空 origin 由后端返回完整 root-only 200）、required
    `direction`（`incoming`|`outgoing`，区分大小写）；optional strict integer `depth`
    1..=2 default 1、`max_nodes` 1..=64 default 64、`max_edges` 1..=100 default 100、
    `max_output_bytes` 1..=262144 default 262144（省略不发送沿用 HTTP 默认，绝不 clamp；
    越界/非整数本地 400 零请求）。`additionalProperties=false`；每次结构合法调用
    恰一次 GET（无 capability preflight/隐式补 pin/自动 re-pin/retry/fallback/自动
    分页/额外 backend 请求/二次 BFS 计算）。200 响应对拍 #293 闭集 13 字段
    （`snapshot_id/root_symbol_id/origin/direction/depth/max_nodes/max_edges/
    max_output_bytes/nodes/edges/partial/work/output_bytes`）并**直接作为
    `structuredContent` 与 `response`（无 wrapper，text JSON 相等）**，绝不二次计算、
    裁剪或伪造；节点 discovery order/root first/min depth、边 12 字段/origin 纯度/
    两端节点存在/方向深度与父边证据、BFS 节点 depth 非降与边按 expanded node
    discovery 顺序分批/组内局部 `relationship_id` 严格升序（不要求全局 ID 升序，
    保留 diamond/cycle/平行边与 incoming 方向）/非 root 节点首现顺序等于节点
    discovery 顺序、精确 compact core `output_bytes`、nullable partial 与 work
    计数/上下界/耦合（完整/节点/边/byte budget 与 root-only 67B exact cap/66B
    cap-1；`node_budget`/`output_byte_budget` 要求 `len(edges)<max_edges` 且恰多
    评价一条未加入候选边，`edge_budget` 要求 `len(edges)==max_edges`、全部返回边
    已评价且恰有 1 条未评价 lookahead 行，未知 origin 0/0 root-only 仅 complete
    `partial=null`）均 fail-closed 校验；畸形/额外/缺失字段或局部可证不符返回
    typed internal，200 错 snapshot_id 返回 typed 409 `snapshot_mismatch`
    + re-pin hint；未知 origin/handle、旧 format-22 缺 origin index typed 409 与
    其余后端 typed 400/404/409/503/500 原样透传并带 `_meta.http_status`/
    retryability，partial 绝不当完整。真实临时 Git+SCIP 两 origins 两固定快照、
    stdio→记录 loopback TCP 实际 GET 与 HTTP 逐字段对拍（incoming/outgoing、
    depth1/2、节点/边/byte K/K+1、67/66B、unknown origin work/partial、unknown
    handle、raw padded/whitespace/LF/CR/wrong pin 409、相邻 >2^53 exact IDs、
    Unicode/`+`/`%2B` origin 编码、old-format typed error/503、本地 malformed
    零请求、mock 畸形响应、同组 13 正控/13 负控共享 fixture 与真实 depth=2 HTTP
    派生顺序负控 fail-closed）在
    `crates/xref-cli/tests/mcp_relationship_neighborhood_serve.rs`；Rust validator
    与 Python helper 共用 `tools/fixtures/relationship-neighborhood-validator-parity.json`
    做 parity 断言；官方 SDK 1.27.0
    真实调用/直连 HTTP 对拍与本地 400 零请求/错 pin 409/相邻 >2^53 ID/schema 校验
    同步于 `tools/verify_mcp_sdk_interop.py`；历史 report verifier 保留 23-tool
    档位并将 #296 的两个 clean 提交固定为 24-tool 历史档位、#297/#298 的两个
    clean 提交固定为 25-tool 历史档位，并保留 #299/#300 的 26-tool 历史档位
    （#301 起当前为 27-tool）。
  - `openxref_mount_file_diff`（#298）：第 25 个只读本地 MCP 工具，薄映射既有
    `GET /api/v1/file/mount-diff`（#292/#290/#294），不改变 HTTP/库/索引/授权、
    旧 24 工具、context、CLI/Web/retained router，不做跨 mount/全仓 diff、自动选代、
    热切、pair 发现或单仓 diff fallback。严格闭集 schema：required 显式 raw 非空
    `old_snapshot_id`、`new_snapshot_id` 与 literal normalized workspace
    `path`（`mount/repo-relative`）；缺/空/纯空白/错类型 pin、非法 path（空、超
    4096 UTF-8 bytes、控制/NUL/反斜杠/绝对/穿越/`.`/`..`/空段）及未知字段本地
    typed 400 零 backend；非空白 padded/wrong/swapped/CR/LF pin 原样一次编码转发，
    由后端返回 typed 409 snapshot_mismatch；path 字面量不 trim/不大小写/Unicode
    归一化/不二次 decode，一次 percent/form 编码。optional strict integer
    `max_output_bytes` 1..=1048576 default 262144、`max_lines` 1..=10000 default
    2000、`timeout_ms` 1..=30000 default 5000（`context_lines` 固定 3 不可传；
    省略不发送沿用 HTTP 默认，绝不 clamp；null/float/string/bool/array/object/
    越界本地 400 零请求）。`additionalProperties=false`；每次结构合法调用恰一次
    GET（无 capability preflight、自动 re-pin/retry/分页/额外读取、无单仓
    file/diff fallback）。200 响应对拍 #292 闭集 26 字段并**直接作为
    `structuredContent` 与 `response`（无 wrapper，text JSON 相等）**：双 pin/
    mount/project/old+new recorded commit/workspace_path/repo_relative_path/path/
    old+new commit+blob/same_blob/context_lines/options/hunks(6 字段 hunk + 4 字段
    line)/output_bytes/line_count/complete/truncated/shallow/diff_note/
    incomplete_reasons 全部字段与身份/路径/commit/blob/OID/hunk 头数值/cursor/
    no_newline/EOF/顺序/行数/byte 下界、same_blob 等价与 complete/partial 规则、
    output/line/timeout/shallow cap 耦合均 fail-closed 校验；`same_blob` 不等于
    完整，零 hunk partial 绝不报 unchanged/complete，不重造 diff 或猜测缺失历史；
    200 错 pair 返回 typed 409 snapshot_mismatch + re-pin hint，畸形/局部矛盾
    返回 typed internal，后端 typed 400/404/409/500/503 原样透传并带
    `_meta.http_status`/retryability（错/反 pair、未捕获/missing object/mode-only/
    provenance/授权/禁用等不压成空结果，错误消息不泄露 roots/mappings/Git stderr/
    主机路径）。真实临时多仓 Git A/B/C 两同名相邻 mount、#294 显式 operator pair、
    serve→loopback TCP→stdio MCP 与直连 HTTP 完整 JSON 对拍（Unicode/空格/`+`/
    `%2B`/CRLF/no-final-LF、same_blob、真实 line_limit partial、mode-only/
    missing object/uncaptured/not_found、错/交换/padded pin、A=A 两次调用、旧 pin/
    dirty live 隔离、本地 malformed 零请求、恰一 GET）在
    `crates/xref-cli/tests/mcp_mount_file_diff_serve.rs`；Rust validator 与
    Python helper 共用 `tools/fixtures/mount-file-diff-validator-parity.json`
    （8 正控/24 负控）做 parity 断言；官方 SDK 1.27.0 独立多仓 mount server
    真实调用/直连 HTTP 对拍与本地 400 零请求/错/交换/padded pin 409/uncaptured/
    mode-only 校验同步于 `tools/verify_mcp_sdk_interop.py`；历史 report verifier
    保留 #297/#298 的 25-tool 历史档位；#301 保留 #299/#300 的 26-tool 历史档位并
    只对当前 27-tool clean binary 接受新工具集合。
  - `openxref_mount_file_blame`（#299）：第 26 个只读本地 MCP 工具，薄映射既有
    `GET /api/v1/file/mount-blame`（#283/#285/#281），不改变 HTTP/库/索引/授权、
    旧 25 工具、context、CLI/Web/retained router，不做跨 mount/全仓归属、自动
    热切/部署或单仓 blame fallback。严格闭集 schema：required 显式 raw 非空
    `snapshot_id`、literal normalized workspace `path`（`mount/repo-relative`，
    非空 <=4096 UTF-8 bytes、无控制/NUL/反斜杠/绝对/穿越/`.`/`..`/空段）与
    strict positive 1-based closed integer `start_line`/`end_line`（`end_line >=
    start_line`、span<=200，绝不 clamp）；fixed budgets `max_lines=200`、
    `max_output_bytes=262144`、`timeout_ms=5000` 不可传/覆盖。缺/空/纯空白/错类型
    pin、非法 path、null/float/string/bool/负数/0/超 u64/反向/超 200 行范围及
    未知字段（含 `root`/`repo`/`mount`/`project`/`commit`/`revision`/`snapshot`/
    budget/Git args）本地 typed 400 零 backend 请求；非空白 padded/wrong/CR/LF/
    `CURRENT` pin 原样一次编码转发，由后端返回 typed 409 `snapshot_mismatch`；
    path 字面量不 trim/不大小写/Unicode 归一化/不二次 decode，一次 percent/form
    编码，保留 Unicode/空格/`+`/`%`/colon。`additionalProperties=false`；每次结构
    合法调用恰一次 GET（无 capability preflight、隐式补 pin/自动 re-pin/retry/
    fallback/分页/额外请求、无 live tree/HEAD/CURRENT 读取或 root/repo/commit/
    revision/Git args 注入）。200 响应对拍 #283 闭集 19 字段并**直接作为
    `structuredContent` 与 `response`（无 wrapper，text JSON 相等）**：
    `snapshot_id/mount/project_name/recorded_commit/workspace_path/
    repo_relative_path/start_line/end_line/max_lines/max_output_bytes/timeout_ms/
    lines/output_bytes/complete/truncated/shallow/moves_copies_followed/
    attribution_note/incomplete_reasons` 全部字段 fail-closed 校验；mount 归一化
    无冒号、project_name 无绝对路径形态/控制字符、recorded_commit lowercase 40/64
    hex、workspace_path == mount + '/' + repo_relative_path 且回显请求 path、
    start/end 回显请求 range、固定 budgets/moves=false/attribution_note、4 字段
    lines 连续覆盖请求范围且 commit/source_path/original_line 原样保留（source_path
    不重写为请求路径或 mount 前缀，rename 保留源路径）、output_bytes 保守下界/cap、
    非 truncated 必须完整覆盖范围、固定顺序唯一 incomplete_reasons 与 complete/
    truncated/shallow 耦合及 output/timeout cap 字节边界；partial/shallow/空 prefix
    绝不压成 complete 空成功，未捕获/缺对象/越 EOF/旧 pin/未启用不当作成功；
    200 错 snapshot_id 返回 typed 409 snapshot_mismatch + re-pin hint，畸形/局部
    矛盾返回 typed internal，后端 typed 400/404/409/500/503（含 `not_found`/
    `mount_file_uncaptured`/`history_object_missing`/`mount_file_provenance_unavailable`/
    `mount_file_authorization_unavailable`/`history_git_unsupported`/`busy`）原样
    透传并带 `_meta.http_status`/retryability，错误不泄露 roots/授权映射/Git stderr/
    主机路径。真实临时多仓 Git A/B+C/dirty、两同名相邻 mount、shallow/missing
    mounts、`--mount-blame-root` 独立授权不借用、`xref serve`→loopback TCP→stdio
    MCP 与直连 HTTP 完整 JSON + 独立 raw `git blame --line-porcelain`/raw blob
    oracle 对拍（Unicode/空格/`+`/`%2B`、CRLF/no-final-LF、rename、range/EOF/
    span=200、固定 output cap partial、错/旧/padded pin、未捕获/not_found/缺对象/
    provenance/授权/未启用、本地 malformed 零 GET、恰一 GET、只读指纹）在
    `crates/xref-cli/tests/mcp_mount_file_blame_serve.rs`；Rust validator 与
    Python `check_mount_blame_data_semantics` 共用
    `tools/fixtures/mount-file-blame-validator-parity.json`（8 正控/32 负控）做
    parity 断言；官方 SDK 1.27.0 独立多仓 mount-blame server 真实调用/直连 HTTP/
    raw oracle 对拍、本地 400 零请求、错/padded/旧 pin 409、past-EOF 400、
    uncaptured/not_found/missing object/root-not-borrowed/disabled typed error 校验
    同步于 `tools/verify_mcp_sdk_interop.py`；历史 report verifier 保留
    #299/#300 的 26-tool 历史档位并只对当前 27-tool clean binary 接受新工具集合。
  - `openxref_mount_file_history`（#301）：第 27 个只读本地 MCP 工具，薄映射既有
    `GET /api/v1/file/mount-history`（#262/#266），不改变 HTTP/库/索引/授权、旧 26
    工具、context、CLI/Web/retained router，不做跨 mount/全仓历史、分页、自动
    热切/部署或单仓 history fallback。严格闭集 schema：required 显式 raw 非空
    `snapshot_id` 与 literal normalized workspace `path`（`mount/repo-relative`；
    非空 <=4096 UTF-8 bytes、无控制/NUL/反斜杠/绝对/穿越/`.`/`..`/空段；Unicode/
    空格/`+`/`%`/colon 字面保留），optional strict JSON integers `limit` 1..=100
    default 20、`max_commits_scanned` 1..=4096 default 256 与 `max_output_bytes`
    1..=1048576 default 262144（采用 #262 现有显式范围/默认，绝不 clamp，无额外
    预算选项；省略即不发送沿用 HTTP 默认）。缺/空/纯空白/错类型 pin、非法 path、
    null/float/string/bool/array/object/负数/0/越界及未知字段（root/repo/mount/
    project/commit/revision/cursor/Git args/snapshot 等）本地 typed 400 零 backend
    请求；非空白 padded/wrong/CR/LF/CURRENT pin 原样一次编码转发，由后端返回
    typed 409 `snapshot_mismatch`；`additionalProperties=false`；每次结构合法调用
    恰一次 GET，无 capability preflight、隐式补 pin/自动 re-pin/retry/fallback/
    分页/额外 Git 查询或 live tree/HEAD/CURRENT 读取。200 响应对拍 #262 闭集 18
    字段与 entry 7 字段（`commit/parents/author_name/author_email/author_time/
    committer_time/subject`）并直接作为 `structuredContent` 与 `response`（无
    wrapper，text JSON 相等）；fail-closed 校验字段名双向闭集（非仅计数）、
    mount 无冒号/project_name 无绝对路径形态/控制字符、recorded_commit lowercase
    40/64 hex、workspace_path == mount + '/' + repo_relative_path 且回显请求
    path、effective limit/scan/output 回显、entry 字段闭集/commit 与 parents OID/
    唯一 entry commit/opaque 字符串元数据/signed i64 时间戳、bounded entries
    数量与 `commits_scanned`/scan 矛盾、精确 serde_json compact entry-sum
    `output_bytes`（非空/空输出一致）与 cap、固定 `renames_followed=false` 与
    rename_boundary_note、固定顺序唯一 `incomplete_reasons` 与 complete/
    truncated/shallow 及 limit/scan/output 计数/预算耦合；缺失/部分/shallow/空
    历史绝不压成 complete 空成功或伪造 entries，未捕获/缺对象/dirty/legacy/旧
    pin/错 pin/未启用不当作成功；200 错 snapshot_id 返回 typed 409
    `snapshot_mismatch` + re-pin hint，畸形/局部矛盾返回 typed internal，后端
    typed 400/404/409/500/503 原样透传并带 `_meta.http_status`/retryability，
    不泄露 roots/授权映射/Git stderr/主机路径。真实临时多仓 Git A/B+C/dirty、
    两同名相邻 mount、shallow/missing/same-OID mounts、`--mount-history-root`
    独立授权不借用、`xref serve`→loopback TCP→stdio MCP 与直连 HTTP 完整 JSON
    及独立 raw fixed Git history oracle 对拍（merge parent、rename boundary、
    Unicode/空格/`+`/`%`/NFC/NFD、K/K+1/scan/output 精确预算、shallow/empty/
    bounded partial、错/旧/padded pin、未捕获/not_found/缺对象/授权/provenance/
    legacy/未启用、本地 malformed 零 GET、恰一 GET、只读指纹、虚构作者/邮箱与
    脱敏断言）在 `crates/xref-cli/tests/mcp_mount_file_history_serve.rs`；Rust
    validator 与 Python `check_mount_history_data_semantics` 共用
    `tools/fixtures/mount-file-history-validator-parity.json`（10 正控/66 负控）
    做 parity 断言；官方 SDK 1.27.0 真实多仓 mount-history server 调用/直连 HTTP/
    raw oracle 对拍与本地 400 零请求/错/padded/旧 pin 409/未捕获/缺对象/同 OID
    不借用/legacy/dirty/未启用校验同步于 `tools/verify_mcp_sdk_interop.py`；
    历史 report verifier 保留 #299/#300 的 26-tool 历史档位并只对当前 27-tool
    clean binary 接受新工具集合。
  - `openxref_search_literal`（#316）：第 28 个只读本地 MCP 工具，薄映射既已
    验收 #315 `GET /api/v1/search/literal`（#314 库层），不改变 HTTP/能力/
    索引/普通 CLI/Web/context/retained/mount/其它 grammar，不改变旧 27 工具
    输入/响应/相对顺序。严格闭集 schema：required 显式 raw 非空
    `snapshot_id`（缺/null/错类型/空/纯空白本地 400 零 GET；非空 raw pin
    含 padded/CR/LF 原样转发、不 trim/自动选 CURRENT/自动切换，wrong pin 由
    HTTP 返回 typed 409 `snapshot_mismatch`）与 raw string `q`（无
    minLength/maxLength；不 trim、NFC/NFD 归一化、大小写折叠、二次 percent
    decode、重写或本地 evaluator；空格/`+`/`%`/Unicode/CRLF 原样一次编码，
    空/regex/多 pattern/filter/超长字符串仍结构合法并转发一次由 HTTP typed
    400），optional omitted-only strict integer `limit` 1..=200 default 100
    （省略不传由 HTTP 默认决定，never clamped；null/bool/float/string/
    negative/zero/>200/overflow 本地 400 零 GET）与 optional omitted-only raw
    string `cursor`（只声明 string、无 minLength/maxLength；空/malformed/
    unsupported-version/wrong-pin/query/kind/case/tampered/非前进/超长原样
    转发一次，由 HTTP typed 400/409，不在本地解析/重算/cap）；unknown/extra
    字段（offset/mount/scope_evidence/kind/literal/budget/URL 等）本地 400 零
    GET；本地优先级 closed schema → required pin → limit → cursor 类型（wrong
    pin + invalid limit 仍本地 400 零 GET），结构合法请求保留 HTTP pin 优先级；
    每个可接受调用恰一次 GET 且参数顺序 `snapshot_id,q,optional limit,optional
    cursor` 各编码一次，无 preflight/retry/自动续页/fallback/第二 GET。200
    闭集 14 字段 #315 response 直接作为 `structuredContent`/`response`（无
    wrapper，text JSON 相等），仅在 200 后 fail-closed 校验 pin（200 wrong
    pin → typed 409 `snapshot_mismatch` + re-pin hint）、effective limit、
    `continuation` 等于请求 cursor presence、续页成功 `next_cursor` 必须与
    输入 cursor 字节不同（输入 opaque 不解析，合法重放允许；同值未前进成功
    fail-closed typed internal）、通过共享 legacy `parse_query`
    绑定 `literal`/`pattern_kind`/`case_sensitive`（不另造 evaluator、不提前
    取代 backend typed errors）、closed 9-field hits 的 path UTF-8 顺序/
    非重叠半开 byte range/坐标与 snippet UTF-16 highlight 界限（明确
    1-based byte `col` 与 0-based half-open UTF-16 highlight 不混用）、fixed
    coordinates、outcome/next_cursor/continuable/global_no_match/budget_
    exhausted_reason/closed 23-field work 与固定 #314 预算 counters；不据
    opaque cursor 声称授权/内容匹配/全局完整性；空 continuation exhausted
    不冒充全局 no-match；零命中 budget_exhausted terminal 不得循环重试；
    partial budget 带 next_cursor；旧 server 404 或 legacy 200 shape 不降级
    成功；backend typed 400/409/413/503/504 原样透传带 `_meta.http_status`/
    retryability；无第二次 GET；annotations 为 readOnlyHint=true/
    destructiveHint=false/idempotentHint=true/openWorldHint=false。真实匿名
    Git A/B + local TCP + stdio（>1200 单文件、>10000 全局逐页 raw HTTP/独立
    raw Git oracle、Unicode Kelvin/长 s/emoji/CJK/CRLF、`+`/`%`/NFC/NFD、dirty
    隔离、真实 cursor 续页/重放/错绑定、空首屏/空尾、local 400 零 GET、typed
    pass-through、old 404/legacy 200、synthetic budget partial/zero-hit、
    response-binding negative matrix）在
    `crates/xref-cli/tests/mcp_search_literal_serve.rs`；官方 SDK 1.27.0
    `tools/verify_mcp_sdk_interop.py` 扩展 discovery/schema/真实调用/直连
    HTTP 对拍/续页/错 pin（28 tools、128 checks、A=154/B=145 proxy requests），
    `tools/test_verify_mcp_sdk_interop.py` 同步；real-project report verifier
    保留 #301..#315 的 27-tool 历史档位并只对当前 28-tool clean binary 接受新
    工具集合。
  - `openxref_context`（#132；#264 薄适配 search；#269 薄适配 exact_path refs
    v2 cursor；#274 薄适配第六分支 symbol_location；#306 薄适配第七分支
    relationship_neighborhood；#308 薄适配第八分支 symbol_details；#312 薄适配
    search item 显式 mount 与 #311 scope 证据绑定）：唯一显式只读 context
    batch 工具，必填非空 `snapshot_id` 与 `items`（JSON Schema
    `minItems=1`/`maxItems=16`，每个 item `oneOf` 八种 typed item：`file`
    必填 `path`、可选 `start_line`/`end_line`；`xref` 必填
    `path`/`line`/`character`、可选 `origin`；`refs` 必填
    `symbol_id`、可选 `limit`/`origin`/`exact_path`/`cursor`（#269：`cursor`
    为 optional string，仅 `exact_path` 字段在场时合法，无自动续页；schema
    `allOf` condition 在缺 `exact_path` 的 legacy 分支禁止任何 present
    `cursor`；`offset` 不被 schema 接受；`exact_path`/cursor 薄适配见下两条）；
    `relationships` 必填 `symbol_id`/`direction`（`incoming`/`outgoing`）、可选
    `origin`/`limit`（1..=100）；#264 `search` 必填字符串 `q`、可选严格整数
    `limit`（类型 integer，1..=200，默认 100，硬上限 200，不 clamp，首屏固定
    offset=0；#312 新增 optional omitted-only literal string `mount`
    `{"type":"string"}` 无 minLength/maxLength，仍 required `["kind","q"]`、
    `additionalProperties=false`；schema 不接受 item 级
    `snapshot_id`/`root`/`offset`/`cursor`/`pin`/额外字段）；
    #274 `symbol_location` 必填 signed i64 JSON integer `symbol_id`（schema
    `required=["kind","symbol_id"]`、`additionalProperties=false`、仅
    `kind`/`symbol_id` 两属性，`type=integer`，`minimum=-9223372036854775808`，
    `maximum=9223372036854775807`；不接受 item 级 `snapshot_id`/`root`/`path`/
    `origin`/`offset`/`cursor`/额外字段）；#306 `relationship_neighborhood`
    必填 exact signed i64 JSON integer `symbol_id`（schema
    `required=["kind","symbol_id","origin","direction"]`、
    `additionalProperties=false`、仅 `kind`/`symbol_id`/`origin`/`direction`/
    `depth`/`max_nodes`/`max_edges`/`max_output_bytes` 八属性，`symbol_id`
    `type=integer`/`minimum=-9223372036854775808`/`maximum=9223372036854775807`，
    `origin`/`direction` 为原始 string 无 minLength/enum，可选选项 schema
    `type=integer`/`minimum=0`/`maximum=18446744073709551615` 及带宽范围说明的
    `default` 1/64/100/262144，省略由 HTTP 默认值生效；不接受 item 级
    `snapshot_id`/`root`/`cursor`/pin/额外字段）；各分支
    `additionalProperties=false`；#308 `symbol_details` 第八分支
    required `kind`/`symbol_id`，可选 omitted-only strict unsigned integer
    `location_limit`/`max_output_bytes`/`max_source_read_bytes`（schema
    `type=integer`/`minimum=0`/`maximum=18446744073709551615` 及带宽范围说明的
    `default` 20/262144/8388608；省略不发送由 HTTP defaults 生效，结构
    null/负/浮点/`1.0`/指数/字符串/bool/数组/对象/超 usize/未知字段本地 400
    零请求；合法 wire `<=0` `symbol_id`/0 或 >max options 原值转发保留 HTTP
    item-local typed 400/500 sibling；`unknown` id 保留 not_found，metadata
    过小保留 `symbol_details_output_byte_budget_too_small`；`symbol_id` 全
    signed i64 含 >2^53 精确；不接受 item 级 `snapshot_id`/root/path/origin/
    cursor/pin/额外字段）；`symbol_details` 成功 data 等于同 pin GET
    `/api/v1/symbols/details` 闭集 24 字段；`work` additive
    `symbol_details_items_ok` 在旧 mock/archive 缺字段时对旧 kind 请求仍
    透传，请求或响应含该 kind 则 fail-closed typed internal；仍 27 工具、
    原始 discovery 顺序不变）。#263 新增的 HTTP `kind=search` item
    由 #264 在既有工具内薄映射，不新增独立工具（tools/list 仍为 27 个）、
    不修改 HTTP/索引/搜索引擎/生产参数：#264 只做结构校验并把 `q` 按原文字节
    （JSON UTF-8，不 trim/归一化/重写）与可选 `limit` 随同一 batch 顶层 exact
    pin 发到唯一一次 `POST /api/v1/context`，仍最多一次固定 loopback POST，
    无独立 `GET /api/v1/search` 转换/预发 GET/自动分页/重试/换代。
    tools/list 描述与 schema 明确声明 1..=16 items、既有 256 KiB 请求上限、
    2 MiB 响应上限、8 MiB 共享 source-file work 预算、5000 ms batch deadline、
    relationship limit<=100、search limit 1..=200(default 100, hard max 200)
    及 #274 signed i64 symbol_location `symbol_id`（raw 原值转发、无
    snapshot/root/path/origin/offset/cursor 额外字段）；
    不隐式补 pin、不 clamp、不拆批、不预发 GET、不自动续页/重试/换代。错误分层：
    本地 schema/serde 结构拒绝（缺/`null`/非字符串 `q`、负/浮点/溢出/字符串/
    bool/数组/对象 `limit`、item 级 `snapshot_id`/`root`/`offset`/`cursor`/
    `origin`/额外字段、symbol_location 缺/非整数/浮点/1.0/指数词法/超 i64/
    字符串/bool/null/数组/对象/错误类型/额外字段、缺顶层 pin/空白 pin 等）
    整批本地 typed `400 bad_request`（`isError:true`、`_meta.http_status=400`、
    零后端请求，不拆分 batch）；HTTP 200 item-local typed 错误
    （`isError:false`、保留 sibling 与旧四种 kind）来自唯一 HTTP source of
    truth：空/仅空白/仅 filter/`sym:`/非法 regex `q` 与整数 `limit` 0/>200
    （可表示 `usize` 的整数原样转发由 HTTP 拒绝）、symbol_location 合法 i64
    <=0 的 bad_request / 未知正整数 not_found / 4097 行
    symbol_location_limit_exceeded / 已知无位置 no_readable_location 成功，
    以及既有 path/line/direction/origin-index 语义错误；
     #269 exact_path refs 的 raw cursor（null/非字符串/空白/畸形/错属）由 HTTP
     200 item-local typed 错误隔离并保留 sibling，无 exact_path legacy refs 的
     任意 present cursor 仍本地 typed 400 零后端请求；错 pin 批级 typed 409
     `snapshot_mismatch` + re-pin hint（pin 优先于 item
    语义、不自动 repin/重试）；超过 256 KiB 的 search `q` 请求体在本地按既有
    契约返回 typed `413 request_too_large`（与 HTTP 同 envelope，零后端请求）；
    2 MiB 响应上限、8 MiB 共享 work 预算、5000 ms batch deadline、
    `complete`/`partial_reason`/`limit_status`/`response_bytes`/`work`（含
    `search_items_ok`、additive `symbol_location_items_ok`、additive
    `relationship_neighborhood_items_ok` 与 additive `symbol_details_items_ok`）
    及每 item error/data shape 原样来自 HTTP，不本地补算/伪造/截断/换代（旧
    mock/archive 响应缺 additive 新字段对旧 kind 请求仍可透传；请求或响应含
    `relationship_neighborhood` 缺对应计数、或含 `symbol_details` 缺
    `symbol_details_items_ok` 时 fail-closed typed internal，绝不冒充新 kind
    成功）；5000 ms batch deadline 仅在
    唯一 POST 内由 HTTP 批次判定
    （expired/超限返回原样 typed `batch_deadline_exceeded`/`limit_status`），
    MCP 不单独实现/重置/补算该 deadline（仅有既有 30s 整请求 wall deadline）。
    search 成功 `data` 与同 pin 直接 GET `/api/v1/search?
    snapshot_id=...&q=...&limit=...&offset=0` 首屏逐字段一致，
    `next_offset`/`complete=false`/`truncated` 只显式返回，后续页必须由调用方
    显式调用 `openxref_search`；MCP 绝不自动 GET、不把 context search item
    改成一个独立 GET search。#312 起无 mount 的 search success `data` 必须
    是旧严格八字段 shape（返回 mount/九字段拒绝，不凭响应升级为 scoped）；
    显式 mount 的 success `data` 必须是 #311 严格九字段 scoped shape，mount
    为 evaluator-resolved canonical 字面且与请求原始字面字节相等、snapshot_id
    同 batch pin，hits/空命中/partial/next_offset/scanned/candidate/limit 耦合
    均按 #309 规则校验；响应按请求 item index/kind/pin **双向**绑定（request
    或 response 任一侧为 search 即要求两侧同 index/kind 均为 search，未经请求
    的 scoped result 不得作为成功呈现；可泛化为通用原则：scope 证据必须由请求
    绑定，既禁止回显未应用请求值/由 hits 推导 scope，也禁止接受未请求的 mount
    证据；错 index/kind/额外/缺字段/错 mount/错 pin 或畸形 success 返回 typed
    internal，200 错 pin 保持 409 snapshot_mismatch；不猜/回显/补造 mount、不
    重试/不第二次 POST）；结构合法 item-local 错误（无 data）也按闭集
    `context-item-error.schema.json` 校验 required `error`/`code` enum/
    `retryable`/可选闭合 `limit` 及 `batch_limit_exceeded`/`batch_deadline_
    exceeded` 条件，畸形/空 error object fail-closed typed internal 且不落入
    success 分支；合法 error 与共享 budget/skipped/partial/response_bytes/
    work.search_items_ok 原样保留，旧 server 对新 scoped 请求整批 typed 400
    直接透传不降级。输入 item 本地严格
    typed 反序列化后原样序列化为一次 `Content-Type: application/json` 的
    `POST /api/v1/context`（保留 Unicode/空格等原值；固定 loopback backend 与
    固定路径，不提供通用 POST/任意方法或路径）；200 响应校验 `snapshot_id`、
    items 长度/对象形状、
    `complete`、`partial_reason`、`limit_status`、`response_bytes` 与 `work`
    计账字段，不一致返回 typed internal，不冒充成功；错误不回落 CURRENT，旧
    format-22 origin 错误保持 item-local typed
    `relationship_origin_index_missing` 且 sibling 继续。
  - **#152 `openxref_context` refs `exact_path` 薄适配**：仅当 refs item 的原始
    JSON 出现 `exact_path` 字段（存在即启用，含显式 null/非法值，不被整批 serde
    吞掉或静默丢弃）时进入新形状。适配器只做结构校验（`kind=refs`、
    `symbol_id` 为 i64，`origin` 可选 string/null，允许字段仅
    `kind/symbol_id/limit/origin/exact_path/offset`；#269 起同一 exact_path
    分支另允许原始 `cursor`，见下条）后，将
    `exact_path`/`limit`/`offset`（及 #269 `cursor`）的**原始 JSON 值原样转发**给
    单次固定 loopback `POST /api/v1/context`；由已验 #150 HTTP batch 契约返回
    item-local typed 错误并保留前后合法项：exact_path null/非字符串/空/非法/
    >4096 UTF-8 字节，limit 负数/超 `usize`/浮点/字符串/bool/数组/对象/null，
    offset 冲突，旧 posting typed 409 `refs_exact_path_unavailable` 等，均不
    吞 batch、不 clamp/fallback/trim/归一化/二次 decode。省略 `cursor` 时合法
    exact refs item 是**第一页**（无 offset/自动分页）；字面 UTF-8 path 原样转发
    且只编码一次；续页可由 #269 在同一 context exact_path refs item 显式携带
    exact v2 cursor（见下条），或由调用方用既有单 `openxref_refs` GET 携带返回的
    exact v2 cursor 请求（跨 path/origin/pin/symbol/旧版 cursor 仍按 #148/#150
    契约 typed 拒绝）。缺 `exact_path` 的 legacy refs item 保持原严格本地 typed
    schema：`offset` 未知字段、`limit=-1`/非整数等仍本地 typed 400 零后端请求，
    `limit:null` 旧省略语义/旧响应 shape/旧错误隔离不变；其它 item、未知字段、
    既有工具名单/旧七工具边界、URL/method 与其它 endpoint 均不扩。适配器仍每次调用最多一次
    固定 loopback POST（无预发/隐藏 GET、无跨端点、无自动 retry/repin/分页/
    本地过滤）；响应逐字段保真（`item.data` 含 `exact_path`/`terminal`/
    `complete`/`next_cursor`/`evidence_*`/`partial_reason`/`work`，每 item
    error、`complete`/`partial_reason`/`limit_status`/`response_bytes`/`work`
    与 `budget` 原样），`text` JSON 与 `structuredContent` 相等；既有 256 KiB
    请求/16 items/2 MiB 响应/8 MiB work/5000 ms deadline 上限不变。schema/
    description 明示 exact_path 首屏/显式 v2 cursor 续页+`openxref_refs` GET
    或 context cursor 续页、structural local 错误与 semantic item-local 错误边界。
    真实 Git A/B 两 origin SCIP +
    TCP/stdio recording proxy 测试扩展在
    `crates/xref-cli/tests/refs_exact_path_serve.rs`（混合 file/xref/legacy/
    exact refs、字面空格/`+`/`%`/CJK、NFC/NFD 正反、default/explicit origin/L1
    fallback、跨页 next_cursor 续页、partial/empty/terminal、null/负数/超大/
    非整数/错误类型 limit 与 exact_path/offset 冲突 item-local、结构错误本地
    400 零请求、错 pin 批级 409、request 413/work 8 MiB 预算结算、旧 posting
    item 409 无隐式重建、TCP 捕获单 POST body 与同 pin direct HTTP 响应逐字段
    对拍），并更新官方 SDK 1.27.0 context 正例包含 exact_path refs item。
  - **#269 `openxref_context` exact_path refs 显式 v2 `cursor` 薄适配**：仅对
    #267 HTTP 契约做既有 tool 的薄适配，tools/list 仍为二十二工具（该票当时
    不新增 item branch；#274 后续添加第六分支见下条）。仅当 refs item 原始
    JSON 出现 `exact_path` 字段时允许
    `cursor` 字段：适配器只做既有结构校验（`kind/symbol_id/limit/origin/
    exact_path/offset/cursor`，未知字段仍本地 400），并将原始 `cursor` 值
    （合法 token 或 null/false/数字/数组/对象/空白/畸形/错属/错快照）**原样
    转发**到唯一一次固定 loopback `POST /api/v1/context`（不丢字段、不 trim、
    不预解码/猜 token、不退回首屏、不额外 GET/preflight/retry/repin/自动分页）；
    合法 token 与 null/false/字符串错误的值由 HTTP 返回 item-local typed 错误
    并保留合法 sibling，与直接同 pin HTTP `POST /api/v1/context` 响应逐字段
    一致；顶层 pin 仍严格原值、错 pin 批级 409 优先。缺 `exact_path` 的
    legacy refs item 任意 present `cursor`（含 null/非字符串）在本地 typed 400
    且零后端请求；其它 item 的 `cursor`/未知字段仍本地结构拒绝。advertised
    JSON schema 在 refs branch 声明 optional `cursor` string 并以 `allOf`
    condition 在无 `exact_path` 时禁止 present `cursor`；raw parser 在
    exact_path 分支接受非法类型以保留 HTTP item-local 错误分层（文档/schema
    描述明示与 SDK schema 的区别）。保持 data/error/complete/terminal/evidence/
    work/next_cursor 与真实 response_bytes，复用同一 8 MiB source/2 MiB output/
    16 items/5 s deadline 预算，无独立缓存/绕过。真实 MCP stdio + loopback
    recording proxy + 真实 Git A/B 两 origin SCIP + literal NFC/NFD/space/`+`/`%`
    + 同 symbol A/B 三页 60/75/70（至少两次显式 continuation、改 limit、
    replay、terminal、no-hit、partial）、与同 pin 直接 HTTP/GET v2 及 raw Git/
    SQLite occurrence-key oracle 对拍、null/false/string 与错 path/origin/
    symbol/snapshot token、offset presence + 成功 sibling、结构拒绝零 POST 与
    合法结构/语义负控每批恰一 POST、16-item/8 MiB work/2 MiB output 预算在
    `crates/xref-cli/tests/mcp_context_exact_refs_cursor_serve.rs`；官方 SDK
    1.27.0 workflow/tests 同步扩展显式 context cursor continuation 与 schema 断言。
  - **#274 `openxref_context` 第六分支 `symbol_location` 薄适配**：仅向既有
    工具添加第六种 item（当前 27 tools）、同一次固定 loopback backend POST；
    不新增独立 tool、GET fallback 或其他查询能力，不改 HTTP 生产代码、搜索/
    索引格式、预算、GET、默认运输、CLI search、mount scope、Web、federation
    或授权。本地 closed schema `kind=symbol_location` + required signed i64
    JSON integer `symbol_id`（`type=integer`, `minimum=-9223372036854775808`,
    `maximum=9223372036854775807`，`required=["kind","symbol_id"]`,
    `additionalProperties=false`），继承外层明确 exact snapshot pin；禁止
    item snapshot/root/path/origin/offset/cursor/额外字段。missing/noninteger/
    float/1.0/exponent/overflow/underflow/string/bool/null/array/object/
    wrong type/unknown field 本地 typed `bad_request`（`isError:true`、
    `retryable=false`、`_meta.http_status=400`、零 backend 请求，整批不拆）；
    合法 i64 0/负数/i64::MIN/i64::MAX/>2^53/unknown positive 以 JSON number
    原值一次 POST 转发，不 clamp/字符串化/舍入；`exact_path` refs/cursor
    raw-forwarding 特殊分支同样接受新 item 并保留兄弟项，local malformed
    symbol_location 在该分支也本地 400 零请求。`data.status=located` 保持原始
    byte coordinates（0-based half-open UTF-8 `start_byte`/`end_byte`、原始
    1-based byte `line`/`col`/`end_line`/`end_col`，非 UTF-16）且与同 pin
    `GET /api/v1/symbols/location` 逐字段一致；known `no_readable_location`
    成功无 location；unknown/<=0/4096/4097 cap、wrong pin、source/response/
    deadline partial 及 typed errors 严格透传；工作计数（`work.
    symbol_location_items_ok`、`file_bytes_read`）、`response_bytes`、
    `limits`/`structuredContent`/backend raw response 逐字段对拍。实际新建
    line-index 扫描按 #270 计费（扫描后 invalid 导致 no_readable 仍计 bytes，
    无候选/未扫描/cheap reject 0）。MCP 不独立计算位置/预算、不自动 fetch/
    repin/preflight、不额外 GET/重试/拆批、不吞 typed errors 或伪造成功；
    旧五 kind/调用/响应兼容，无新 tool/capability。测试：`mcp_stdio.rs`
    mock recorder/local schema/raw signed i64 单 POST/零请求/旧响应兼容；
    `crates/xref-cli/tests/mcp_context_symbol_location_serve.rs` 真实 Git/SCIP
    A/B + stdio + recording proxy + direct GET/POST + raw Git blob oracle
    （同 bare ID/同名、CRLF/non-BMP byte coords、known external no_readable、
    4096/4097 cap、large file 10 repeats/shared file/search budget、扫描后
    invalid no_readable 仍计 bytes、unknown/<=0 sibling isolation、wrong/padded
    raw pin、mixed exact_path cursor+symbol_location、response_bytes partial、
    read-only）；`refs_exact_path_serve.rs` 同步七分支 schema；官方 pinned MCP
    SDK 1.27.0 `tools/verify_mcp_sdk_interop.py` 扩展 handshake/discovery/
    schema/调用及 context symbol_location 正例与本地结构/越界 i64/typed errors/
    repeated workflow，`tools/test_verify_mcp_sdk_interop.py` 同步报告期望；
    `tools/test_api_v1_schema.py` 同步 OpenAPI/description 断言。复现：
    `cargo test --locked -p xref-cli --test mcp_stdio -- --nocapture`、
    `cargo test --locked -p xref-cli --test mcp_context_symbol_location_serve -- --nocapture`、
    `python tools/test_verify_mcp_sdk_interop.py -v`、
    `XREF_BIN=... python tools/verify_mcp_sdk_interop.py --binary ...`。
  - **#306 `openxref_context` 第七分支 `relationship_neighborhood` 薄适配**：
    仅向既有 `openxref_context` 工具添加第七种闭集 item，仍 27 tools、无新
    tool/capability/GET/BFS/预算/索引/HTTP 契约变更，同一 `POST /api/v1/context`
    转发给 #304 HTTP item（同一 16 items/2 MiB response/8 MiB source/5 s
    deadline）。本地闭集 schema 与 #304 structural wire 同义：required exact
    signed i64 JSON integer `symbol_id`（`minimum=-9223372036854775808`/
    `maximum=9223372036854775807`，>2^53 原值不经浮点；合法 <=0 为 HTTP
    item-local bad_request，不本地升级整批）、raw string `origin` 与
    `direction`（空/NUL/非法 direction 保持 HTTP item-local 错误）、optional
    omitted-only strict unsigned integer `depth`/`max_nodes`/`max_edges`/
    `max_output_bytes`（schema `minimum=0`/`maximum=18446744073709551615`，
    业务范围/默认 1..=2/1..=64/1..=100/1..=262144 委托 HTTP defaults；显式
    omitted 保持缺键，0/>max 原值转发保留 sibling，不 clamp）。缺失/null/
    bool/float/1.0/exponent/string/wrong-type/out-of-wire-range 及 item 级
    snapshot_id/root/cursor/pin/额外字段/未知 kind 本地 typed 400 零 backend
    请求（含与 exact_path refs raw-forwarding 分支混合时）；合法结构 batch 恰一次
    POST、原始顺序/值/options 省略语义不变。响应 `response` 逐字段等于同 pin
    直接 HTTP batch，`data` 等于同 pin GET `/api/v1/symbols/relationship-neighborhood`
    闭集 13 字段（nodes/edges/partial/work/exact compact output_bytes/深度/BFS
    discovery order/raw parallel/diamond/cycle/self-loop），unknown non-empty
    origin 为完整 root-only 200，unknown id/旧 format-22 origin index/max_output_bytes
    小于 root projection 等错误保持 item-local 隔离；0 source work（raw
    metadata 不读源码，`work.file_bytes_read` 0；graph bytes 非 source read）。
    大字段累积 2 MiB response cap 下合法 file 前置/被跳过后置分别产生实际
    source bytes / 0 source bytes，超预算 item 为 typed batch_limit_exceeded
    无 data 不截断。旧 archive/mock 响应缺 `relationship_neighborhood_items_ok`
    仅对旧 kind 请求透传，请求含新 kind 时 fail-closed typed internal。测试：
    `mcp_stdio.rs` 新增 mock 单 POST/raw i64/options/本地结构零请求/旧响应负控、
    真实 Git/SCIP 两 origin 富图 parity/13-field GET/unknown origin/high IDs/
    semantic item-local/wrong pin、dense 大字段 file-before/file-last response
    cap/source work；`mcp_context_symbol_location_serve.rs`、`refs_exact_path_serve.rs`
    与 SDK verifier 同步七分支 schema/checks；官方 SDK 1.27.0 真实 workflow
    增加 mixed + zero-source + local structural 400 + wrong pin 检查（116 checks）。
  - **#308 `openxref_context` 第八分支 `symbol_details` 薄适配**：仅向既有
    `openxref_context` 工具添加第八种闭集 item，仍 27 tools、原始 discovery
    顺序不变、无新 tool/capability/GET/独立 evaluator/源码缓存/本地预算计费/
    索引/HTTP 契约变更，同一 `POST /api/v1/context` 转发给 #307 HTTP item
    （同一 16 items/2 MiB response/8 MiB source/5 s deadline）。本地闭集
    schema 与 #307 structural wire 同义：required exact signed i64 JSON integer
    `symbol_id`（`minimum=-9223372036854775808`/`maximum=9223372036854775807`，
    >2^53 原值不经浮点；合法 <=0 为 HTTP item-local bad_request，不本地升级
    整批）、optional omitted-only strict unsigned integer `location_limit`/
    `max_output_bytes`/`max_source_read_bytes`（schema `minimum=0`/`maximum=
    18446744073709551615`，业务范围/默认 1..=100/1..=262144/1..=67108864
    委托 HTTP defaults；显式 omitted 保持缺键，0/>max 原值转发保留 sibling，
    不 clamp）。缺失/null/bool/float/1.0/exponent/string/wrong-type/out-of-
    wire-range 及 item 级 `snapshot_id`/root/path/origin/cursor/pin/额外字段/
    未知 kind 本地 typed 400 零 backend 请求（含与 exact_path refs
    raw-forwarding 分支混合时）；合法结构 batch 恰一次 POST、原始顺序/值/
    options 省略语义不变。响应 `response`/`limits`/`work` 逐字段等于同 pin
    直接 HTTP batch，`data` 等于同 pin GET `/api/v1/symbols/details` 闭集
    24 字段（raw metadata/null、locations/status/invalid rows/partial/work、
    raw 0-based half-open UTF-8 byte 偏移与 1-based byte line/col、精确
    compact UTF-8 `output_bytes`）；unknown positive 404、metadata too small
    500 `symbol_details_output_byte_budget_too_small`、item 内层
    `source_read_budget` partial 成功与外层 `request_work_bytes`/deadline typed
    limit 无 data/尾部 skipped 严格区分；共享 source work 由 HTTP 权威计账，
    MCP 不本地重复计费/不算预算/不引入跨 item cache；旧 archive/mock 响应缺
    `symbol_details_items_ok` 仅对旧 kind 请求透传，请求或响应含新 kind 时
    fail-closed typed internal。测试：
    `crates/xref-cli/tests/mcp_stdio.rs` 新增 mock 单 POST/raw signed i64/options
    省略与显式/本地结构零请求（含 wire `1.0`/`1e0`）/旧响应负控；真实
    Git/SCIP A/B+dirty C 两 origin、同文件多位置与跨文件、真实存在 odd ID
    >2^53、metadata/null、invalid row、unknown/no-read、K/K+1、compact bytes、
    ordinary parser 与真实 exact_path refs v2 cursor 混批、raw 1.0/1e0 零 POST、
    语义业务错误一次 POST 保留 refs sibling、wrong pin 409；8×1 MiB 同文件每项
    一次缓存复用但跨项重扫恰好耗尽 8 MiB、后续 zero-source sibling 成功、
    再下一正字节 item typed 拒绝、内层小于文件长度 partial 成功且同批 file
    sibling 可读，实际 response bytes/header/work/typed limits；
    `mcp_context_symbol_location_serve.rs` 新增 2 项真实 proxy/stdio 对拍；
    `refs_exact_path_serve.rs`/`mcp_context_symbol_location_serve.rs` schema
    断言更新八分支；`tools/verify_mcp_sdk_interop.py` 新增 5 checks（mixed
    siblings/work、exact_path cursor mixed+repeat、38 类 local structural 400
    零请求、语义业务错误 sibling、wrong pin 409）并同步 121 checks / A=152,
    B=144 proxy 计数；`tools/test_verify_mcp_sdk_interop.py` 同步报告期望；
    官方 SDK 1.27.0 真实 27 tools 原始顺序/8 分支 schema/新 checks 验证。
  - **#312 `openxref_context` search item 显式 `mount` 与 scope 证据绑定**：
    仅对既有 `openxref_context` 的 search item 新增 omitted-only literal string
    `mount` 薄映射 #311 HTTP `POST /api/v1/context` `kind=search` 显式 scope
    分支；不新增 tool（仍 27 tools/原顺序）、kind（仍八分支）、counter/
    endpoint/capability/evaluator，不改 HTTP/Web/CLI search，不实现 item
    continuation/自动翻页，父 #33/#42 路线保持 open。本地闭集 search item
    保持 required string `q`、optional strict `limit` 1..=200 default 100 旧
    行为；`mount` 仅省略或 JSON string 合法，显式 null/number/bool/array/object、
    unknown field、item 级 `offset`/`cursor`/`snapshot_id`/`root`/`pin`/extra
    均本地结构 typed 400 bad_request 且零后端 POST，普通严格 parser 与同批
    `refs.exact_path`/cursor raw-forwarding parser 等价（既有 exact i64 等其它
    kind 不回归）。present string（含空/非规范/Unicode/NFC/NFD/空格/`+`/
    `%2B`/字面 `%`）不 trim/解码/归一化，原 JSON 字符串逐字转发给 #311 后端
    按 item-local typed 400/404/409 保留 siblings；合法 batch 仅发一次同 pin
    `POST /api/v1/context`，无额外 GET/capabilities/catalog preflight、无 retry/
    fallback、无本地搜索/预算实现（`work`/shared budget 原样来自 HTTP）。响应
    按请求 item index/kind/pin 绑定：仅请求 search item 做窄绑定校验，response
    同 index/kind 必须匹配；无 mount success 必须是旧严格八字段（返回 mount/九
    字段拒绝，不能凭返回 mount 把 unscoped 改成 scoped）；有 mount success 必须
    是严格九字段 scoped shape 且 evaluator-resolved mount 精确等于请求字面、
    snapshot_id 同 batch pin，空 hits/partial/next_offset/scope 证据同样必验；
    旧八字段/另一合法 mount/错类型/额外或缺失字段/错 pin/错 index 或 kind/
    畸形 success 均 fail-closed typed error（200 错 pin 保持 409
    snapshot_mismatch），不猜/回显/补造 mount、不根据 hits 推导 scope、不发送
    第二次请求；结构合法 item-local 错误（无 data）与共同预算/skipped/partial/
    response_bytes/work.search_items_ok 原样保留，旧 server 接收新 scoped 请求
    整批 typed 400 直接保留不降级，旧请求旧 response 保持兼容。真实测试：
    `crates/xref-cli/tests/mcp_stdio.rs` 受控 mock 覆盖本地 schema 双 parser、
    旧 8/scoped 9 正反控、正常与空命中 synthetic response-shape 负控、item-local
    错误/sibling/work/partial 保留、旧 server 400 与单 POST 零 retry；新增
    `crates/xref-cli/tests/mcp_context_search_mount_serve.rs` 真实 `.repo` 多
    mount Git A/B（父/嵌套/邻居/同名 project/Unicode/空格/`+`/`%` NFC/NFD/
    dirty live/子集/legacy）、MCP stdio→记录完整 raw TCP→原 POST body 直发
    HTTP 逐字段与 response_bytes 原始字节对拍、混合 scoped/unscoped、未知/未选/
    空/legacy mount sibling 隔离、真实短 literal no-hit 与 hit scan+render、
    真实 8 MiB 共享预算（7×1 MiB no-hit 后 hit scan 达 cap 但 render 拒绝仍
    计费、0-source sibling 在精确 cap 后成功、下一次正读取拒绝、尾项
    skipped）、dense 500/501 首屏 scope+next_offset 且续页仅走既有单独
    `openxref_search`/GET（不自动继续）、合法 batch 含 exact_path cursor +
    large i64 回归及 local invalid 零 POST；官方 SDK 1.27.0
    `tools/verify_mcp_sdk_interop.py` 更新 schema 断言并新增
    `context_search_mount` / `context_search_mount_local_validation_and_typed_
    errors`（真实多 mount server 经既有 `client_mount_basename` 单 POST/实际
    HTTP body 逐字节与字段对拍、mixed 10-item 含空/partial/Unicode/dirty/
    item-local errors、local 20 类结构错误零 POST、exact_path cursor+large i64
    batch、wrong pin 409、受控旧 server 整批 400），checks 123→125、A/B
    proxy 计数保持 152/144；`tools/test_verify_mcp_sdk_interop.py` 同步 report
    期望；历史报告不重写。不宣称生产/全树/Android17 性能提升。
  - **#153 `openxref_symbols_qualified`**：薄映射既有
    `GET /api/v1/symbols/name-qualified`（#119），只读一页固定快照全限定符号
    精确 Top-K。必填显式非空 `snapshot_id`、独立字面 `container` 与 `name`，
    可选严格整数 `limit`（默认20、1..=100，不 clamp）；schema `required=
    ["snapshot_id","container","name"]`、`additionalProperties=false`、
    `container`/`name` `minLength=1/maxLength=4096`、`limit minimum=1/maximum=100/
    default=20`。`container`/`name` 不 trim、不拆 `::`/`.`、不大小写折叠、不做
    NFC/NFD 归一化、不猜不合成，各自一次 percent encode 原样转发；无 capability
    预检 GET、无自动 repin/retry/分页/位置/总数/游标或 fallback 路由。结构错误
    （缺 pin/空/空白 pin、缺/错类型 container/name、非整数/错误类型/null limit、
    未知字段）本地 typed `400 bad_request` 零后端请求；字面 container/name
    （含空/NUL/超 4096 字节）与整数 limit（含 0/101/负数）原样转发让后端保持
    pin 优先/typed 400 语义。后端 `409 symbol_name_qualified_unavailable` 与错
    pin `409 snapshot_mismatch`（带 re-pin hint）严格区分，合法结构恰一次 GET；
    响应 `snapshot_id`/`container`/`name`/`limit`/`entries[]`/`outcome`/`work`
    逐字段保真：四态 `complete`/`truncated`/`budget_exhausted`/
    `missing_qualification_metadata` 不压平，后两类空 `entries` 明确不是无结果/
    404/complete，保留 4096 scan budget 与全部 `work` counters（`algorithm`/
    `scan_budget`/`scanned_rows`/`matches_seen`/`unqualified_container_rows`/
    `entries_returned`/`cursor_probes`/`sqlite_vm_steps`）；不生成位置/总数/游标，
    不自动续页。`structuredContent` 为 `{snapshot_id, requested:{container,name,
    limit}, provenance:{endpoint:"/api/v1/symbols/name-qualified",snapshot_id},
    limits:{limit,returned_entries,outcome,algorithm,scan_budget,scanned_rows,
    matches_seen,unqualified_container_rows,entries_returned,cursor_probes,
    sqlite_vm_steps}, response}`，`text` JSON == `structuredContent`。真实 Git
    A/B + 两容器同名不同身份 + 空格/CJK/字面 `+%_`/NFC/NFD 正反 + limit 边界 +
    真实有界 4096 预算 `budget_exhausted` 与缺限定元数据 fixture 的 TCP/stdio
    recording proxy 测试在 `crates/xref-cli/tests/symbol_name_qualified_serve.rs`
    （每个成功/后端错误恰一次 GET 或本地结构错误零请求，与同 pin direct HTTP
    和 #118 库 oracle 逐字段对拍），官方 SDK 1.27.0 正例/负例（本地结构 400
    零请求、整数越界/空 container 转发 typed 400、错 pin pin 优先 409
    snapshot_mismatch + re-pin hint、未启用服务 409
    `symbol_name_qualified_unavailable`）及旧 workflow 回归同步更新。
  - **#155 `openxref_symbols_location`**：薄映射既有
    `GET /api/v1/symbols/location`（#105），只读固定快照单符号身份证据位置。
    必填显式非空 `snapshot_id` 与单个整数 `symbol_id`；schema `required=
    ["snapshot_id","symbol_id"]`、`additionalProperties=false`、`snapshot_id
    minLength=1`、`symbol_id type=integer minimum=1 maximum=i64::MAX`。无
    capability 预检 GET、无自动补 pin/repin/猜同名/候选或多位置查询/隐式 file
    请求/retry/fallback，合法结构恰一次 GET（encoding once）。结构错误（缺/
    空/空白/非字符串 snapshot_id、缺/非整数/字符串/浮点/null/bool/数组/对象/
    超 u64 整数 symbol_id、未知字段）本地 typed `400 bad_request` 零后端请求；
    可精确表示的 JSON 64 位整数（含 0、负数、> int64 至 u64::MAX）原样十进制
    转发由后端 typed 400，且保留后端 pin 优先（错 pin + 非法整数 symbol_id →
    `409 snapshot_mismatch` + re-pin hint）；超 u64/非整数范围本地拒绝并在
    schema/description 明示。响应 200 逐字段保真：`snapshot_id`/`symbol_id`/
    `name`/`scheme`/`kind`/`lang`/`container`/`status` 完整 identity 与
    `status`；`status=located` 时原始 `location` 字段原样（`location_id`/
    `path`/`role`/`start_byte`/`end_byte`/`line`/`col`/`end_line`/`end_col`；
    role definition/declaration 不改写，start/end_byte 为 0-based half-open
    UTF-8 byte，line/col/end_line/end_col 是索引缓存原始 1-based byte column，
    不转换/不声称 UTF-16，也不隐式读文件或重算范围）；`status=
    no_readable_location` 时 200 保留完整 identity/status 且无 `location`
    字段；未知 id `404 not_found`、错 pin `409 snapshot_mismatch`、4097 候选
    硬上限 `500 symbol_location_limit_exceeded` 各自 typed 区分、无隐式重试，
    错误响应不伪造 `response`/`location`；`text` JSON == `structuredContent`。
    `structuredContent` 为 `{snapshot_id, requested:{symbol_id}, provenance:
    {endpoint:"/api/v1/symbols/location",snapshot_id}, status, identity:{...},
    [location], response}`（`response` 为 HTTP 响应逐字段原样）。真实 Git A/B
    两代 + 真实 TCP/stdio recording proxy 测试在
    `crates/xref-cli/tests/symbol_location_serve.rs`（#153 同名异身份
    Outer.run/Other.run 经 qualified 取 ID 后查位置、两个不同文件、definition
    优先/declaration-only/无 location、真实 C pipeline definition+declaration、
    CRLF+é 与 emoji/CJK CRLF 的原始 byte col 对拍固定 Git blob 且明确不等于
    UTF-16 col、无 location 200、未知 id 404、4097 候选 500、A/B 错 pin 409 +
    re-pin hint、整数边界转发 typed 400 与本地结构错误零请求、dirty 工作树
    排除、每次成功/后端错误恰一 GET 并与同 pin direct HTTP/#104 库 oracle
    逐字段对拍、text==structuredContent），官方 SDK 1.27.0 正例
    `openxref_symbols_qualified → openxref_symbols_location → 显式
    openxref_file/openxref_refs` 链每步独立固定 pin，以及 location 负例
    （本地结构零请求、整数边界转发 400、未知 id 404、错 pin pin 优先 409、
    no_readable_location 200、4097 硬上限 500）同步更新。
  - **#157 `openxref_symbols_prefix`**：薄映射已验收 #103
    `GET /api/v1/symbols/name-prefix`，只读有界符号名前缀 Top-K 候选发现。
    必填显式非空 `snapshot_id`、必填 UTF-8 字面 `prefix`，可选严格整数
    `limit`（默认20、1..=100，不 clamp）；schema `required=["snapshot_id",
    "prefix"]`、`additionalProperties=false`、`prefix minLength=1/
    maxLength=4096`、`limit type=integer minimum=1 maximum=100 default=20`。
    `prefix` 不 trim、不大小写折叠、不 NFC/NFD 归一化、不拆 `::`/`.`、不把
    `%`/`_`/`*` 当通配符，按一次 percent/form 编码原样转发（字面 `+` 为
    `%2B`、`%` 为 `%25`）；无 capability 预检 GET、无隐式 location/file
    查询、无自动 repin/retry/fallback/分页、无隐式补 pin。结构错误（缺/空/
    空白/非字符串 pin、缺/null/错类型 prefix、non-integer/null/float/
    wrong-type limit、未知字段）本地 typed `400 bad_request` 零后端请求；
    字面空/NUL/超 4096 字节 prefix 与精确 64 位整数 limit（含 0/负数/
    i64::MIN/>i64 至 u64::MAX）原样一次转发，由后端 typed 400 并保留 pin
    优先（错 pin + 上述非法值仍 409 snapshot_mismatch + re-pin hint）；超
    u64 整数（无法精确保留）本地 400。合法结构恰一次固定 loopback GET，响应
    五字段 `snapshot_id/prefix/limit/entries/truncated` 逐字段保真：entry
    仅含 `symbol_id/name/scheme/kind/lang/container`（`container` JSON null
    保留），按 `name` UTF-8 字节序再 `symbol_id` 序，不重排/合并/过滤，不
    join `symbol_locations`（无位置 orphan 身份仍返回且不伪造位置），不生成
    `total`/`cursor`/`next_cursor`/`work`/位置字段，`truncated=true` 仅由
    K+1 lookahead 证明且不宣称完整。`structuredContent` 为 `{snapshot_id,
    requested:{prefix,limit}, provenance:{endpoint:"/api/v1/symbols/
    name-prefix",snapshot_id}, response}`，`text` JSON == `structuredContent`。
    真实 Git A/B 两代 + 真实 TCP/stdio recording proxy 测试在
    `crates/xref-cli/tests/symbol_name_prefix_serve.rs`（同名不同 scheme/
    container/kind/lang 身份、空/null container 与 orphan、literal `%`/`+`/
    空格/NFC/NFD/大小写、4096/4097 字节、K/K+1/default/1/100、非法参数及
    错/跨代 pin 优先、dirty 工作树排除、每成功/后端错误恰一 GET 或本地结构
    错误零请求、与同 pin #103 HTTP 及 #102 库逐字段对拍），官方 SDK 1.27.0
    正例 `openxref_symbols_prefix → 显式选择 symbol_id → openxref_symbols_
    location → 显式 openxref_file/openxref_refs` 链（同名不自动选择、orphan
    不伪造位置、每步独立固定 pin）及 prefix 负例/状态控制同步更新。
  - **#320 `openxref_symbols_prefix_pages`**：第 29 个只读本地 MCP 工具，薄映射
    已验收 #319 `GET /api/v1/symbols/name-prefix/pages`，保留旧 28 工具输入/
    响应/相对顺序、旧 HTTP/capabilities/索引/context/Web/retained 不变。
    闭集 schema required raw 非空 `snapshot_id`、literal UTF-8 非空 <=4096
    bytes 无 NUL `prefix`，optional omitted-only strict integer `limit`
    1..=100 default 20（never clamped）与 optional omitted-only 非空 ASCII opaque
    `cursor` <=4096 bytes；空/NUL/超长 prefix、空/非 ASCII/超长/wrong-type
    cursor、limit null/bool/float/string/0/101/negative/overflow、缺/空/空白
    pin、unknown/extra/duplicate 字段（offset/page_size/mount/budget/URL/root/
    repo/commit）本地 typed 400 零 GET，结构合法则恰一次 GET 且 query 顺序
    `snapshot_id,prefix[,limit][,cursor]`、各一次编码、cursor 原样透传不解析/
    重算/当授权；无 capability preflight/retry/auto-pagination/re-pin/fallback。
    200 闭集 9 字段 response 直接作为 `structuredContent`/`response`（无
    wrapper，text JSON 相等），fail-closed 校验 pin（200 wrong pin -> 409
    snapshot_mismatch + re-pin hint）、prefix/limit/continuation echo、6 字段
    entries 的完整 signed i64 wire 精度（-2^63..=2^63-1，含负/0/>2^53）、
    prefix membership/strict `(name UTF-8 bytes, symbol_id)` 顺序/唯一 ID、
    outcome/next_cursor/global_no_match 耦合、16 字段 keyset work 全部行/段/
    VM-step/candidate 关系，以及 next_cursor 与输入 cursor 原始字节相同则
    typed internal；旧 Top-K 200/HTML/畸形 response 不降级成功；backend typed
    400/409/413/500/503 原样透传 `_meta.http_status`/retryability。annotations
    为 readOnlyHint=true/destructiveHint=false/idempotentHint=true/
    openWorldHint=false。真实匿名 Git/SCIP A/B + actual TCP `xref serve` + raw
    MCP stdio（dense 10k/100k 真实 output-cursor 全量遍历 10020/100020
    identities、101/1001 页、首屏 1123/纯同名续页 1130/跨桶 1146 VM steps、
    高 i64->低 ID 后继 K/K+1、Unicode/NFC/NFD/percent/space、旧 pin/重放/
    换 page size、空终态、长 name/413、精确 2,097,152/2,097,153 MCP body
    边界、typed pass-through/response negative matrix/no-write）在
    `crates/xref-cli/tests/mcp_symbols_prefix_pages_serve.rs` 与
    `tools/test_api_v1_schema.py`；官方 SDK 1.27.0 真实 Git A/B 首屏/续页/
    错 pin/本地 400 零请求在 `tools/verify_mcp_sdk_interop.py`（29 tools、
    131 checks、A=156/B=146）。
  - **#163 `openxref_file_find`**：薄映射已验收 #156
    `GET /api/v1/file/find`，只读固定快照整文件单行字面 occurrence 查找。
    必填显式非空 `snapshot_id`、literal `path`、单行 literal `needle`，可选
    严格整数 `limit`（默认 20、1..=200，不 clamp）；schema `required=
    ["snapshot_id","path","needle"]`、`additionalProperties=false`、`path/
    needle type=string minLength=1 maxLength=4096`、`limit type=integer
    minimum=1 maximum=200 default=20`。`path` 为规范化索引内相对路径字面
    （NFC/NFD、空格、`+`、`%`、CJK 均为普通字符），`needle` 为 case-sensitive
    单行 UTF-8（无 NUL/CR/LF）；两者不 trim、不折叠、不做 NFC/NFD 归一化、
    不二次 decode、不当 glob/regex，按一次 percent/form 编码原样转发
    （字面 `+` 为 `%2B`、`%` 为 `%25`、空格 `%20`）。无 capability 预检 GET、
    无隐式补 pin/自动 repin/retry/分页/隐式读源文件/total/cursor/budget 覆盖
    或 fallback 路由。**结构与边界硬校验全部在本地下、零后端请求**：
    缺/空/空白/非字符串 `snapshot_id`、缺/null/错类型 `path`/`needle`、空/
    control/NUL/反斜杠/冒号/绝对/越界/空段或 UTF-8 字节 >4096 的 `path`、
    空/NUL/CR/LF 或 UTF-8 字节 >4096 的 `needle`、non-integer/null/float/
    wrong-type 或超出 1..=200（含 0、负数、>200 至 u64::MAX）的 `limit`、未知
    字段含 `budget`/`cursor`，均本地 typed `400 bad_request` 零后端请求（即使
    同时错 pin 也先本地拒绝，绝不走 transport 414/不泄露内部错误）；仅**结构
    合法且在上限内**的请求才转发一次并保留后端错 pin 优先 `409
    snapshot_mismatch` + re-pin hint、404 及 500 等 typed 错误。合法结构恰一次
    固定 loopback GET；200 响应七字段
    `snapshot_id/path/needle/limit/entries/outcome/work` 逐字段保真：
    `entries` 保留同文件 `byte_start` 升序与重叠匹配，每项精确六字段 `line/
    character/end_line/end_character/byte_start/byte_end`（UTF-16 与 UTF-8
    byte 0-based half-open 坐标，不改写/不重排/不生成 snippet），`work` 保留
    `algorithm/scan_budget_bytes/bytes_read/bytes_scanned/files_read/
    files_scanned/matches_seen/entries_returned`；`outcome` 三态
    `complete/truncated/budget_exhausted` 不压平，`budget_exhausted` 空/部分
    `entries` 明确是 partial/unknown，绝非 no-hit/404，固定 8 MiB 预算不可由
    参数提高。404 not_found（缺失/捕获跳过）、409 snapshot_mismatch、
    `409 file_content_unavailable`（脱敏）、500/401 等后端错误原样 typed
    envelope，无本地 response 伪造。`structuredContent` 为 `{snapshot_id,
    requested:{path,needle,limit}, provenance:{endpoint:"/api/v1/file/find",
    snapshot_id}, response}`（无 `limits` 字段），`text` JSON ==
    `structuredContent`。真实 Git A/B + 5000+ 行/overlap/CRLF/裸 CR/emoji/
    Unicode/NFC/NFD + 8 MiB 真实 budget_exhausted + dirty exclusion + 401/404/
    409/500 controlled mock 测试在 `crates/xref-cli/tests/file_find_serve.rs`；
    官方 MCP Python SDK 1.27.0 真 stdio+loopback TCP proxy 与 raw `/api/v1/file/
    find` HTTP 逐字段对拍覆盖 `tools/verify_mcp_sdk_interop.py`；公开 Linux
    v6.12 `kernel/sched/fair.c`（pinned commit/sha256）`update_load_avg` 前 20
    项与 raw `git show` blob oracle 对拍脚本为
    `tools/verify_mcp_file_find_linux_fair.py`（分阶段 cleanup：MCP stdin
    关闭/communicate 顺序修正，mcp/proxy/server/workdir 各自兜底；仅 cleanup
    确认后输出成功且 exit 0，清理失败输出 typed failure、exit 非零且仍清除
    临时目录；正负回归 `tools/test_verify_mcp_file_find_linux_fair.py`）。
    工具发现当前为二十九（#253 已新增只读 `openxref_files_basename`，#289 起新增
    只读 `openxref_symbol_details`，#296 起新增只读 `openxref_relationship_neighborhood`，
    #298 起新增只读 `openxref_mount_file_diff`，#299 起新增只读
    `openxref_mount_file_blame`，#301 起新增只读 `openxref_mount_file_history`，
    #316 起新增只读 `openxref_search_literal`，#320 起新增只读
    `openxref_symbols_prefix_pages`，既有二十八工具全部保留）；
    #160/#161 冻结任务/取样/历史归档保持十工具记录不改写，verifier 强制同一
    fixed binary 的 A/B session 使用同一 exact inventory 并绑定 build commit
    （已知历史基线 `8dfdec5...`=十工具、`73e9e06...`=十一工具、
    `2ebdf92...`=十二工具、`904bed80...`=十三工具（#167 实现提交
    `c52a390...` 同档保留）、`d9ad404...`=十四工具（#170 实现提交
    `cf28c0f...` 同档保留）、`27f9d019...`=十五工具（#174 实现提交的实际
    15 工具报告同档保留）、#176 两个独立 16 工具实跑提交
    `333fcda7...`/`5773a8cc...`=十六工具、#178 实现提交
    `3a1bd3f...`=十七工具（历史十七档位保留）、#245 精确实现/修复/验收提交
    `0d87b5e...`/`97e6166...`/`5d04209...`/`57087a6...`/`1675d6f...`/
    `c93ee32...`=十八工具（历史十八档位保留；只接受该精确提交集合，不全局
    接受任意十八）、#247 四个精确实现/修复/验收提交 `1357a561...`/
    `f37cc1a...`/`b8a0a7d...`/`1c1ce90...`=十九工具（历史十九档位保留；只
    接受该精确提交集合，不全局接受任意十九）、#249/#248/#250 九个精确 clean
    提交 `c40f7b5...`/`1cbfeaf...`/`98ff8b0...`/`d3095d1...`/`4e9d4ed...`/
    `b882a3f...`/`798d630...`/`4397b69...`/`2bdabb7...`=二十工具（#249 起新增
    只读 `openxref_file_symbols`，历史二十档位保留；只接受该精确提交集合）、
    #251/#252 五个精确 clean 提交 `b53e0c8...`/`00fce2e...`/`b6c4160...`/
    `39ea334...`/`c68ce93...`=二十一工具（历史二十一档位保留；只接受该精确提交集合）、
    #253 精确 clean 提交 `e3ce794...`/`8f05066...`/`c6c61f8...`=二十二工具
    （历史二十二档位保留，不把旧 22-tool 报告改写为 23）、#289/#293/#294/#295
    21 个精确 clean 提交（如 `e37e413...`/`c6da53b...`/`8d57ac8...`/`71a088e...`，
    完整集合见 verifier）=二十三工具（历史二十三档位保留，不把旧 23-tool 报告
    改写为 24）、#296 精确 clean 提交 `d95eb82...`/`5b73ce6...`=二十四工具
    （历史二十四档位保留，不把旧 24-tool 报告改写为 25）、#297/#298 精确 clean
    提交 `34fa165...`/`b609eff...`=二十五工具（历史二十五档位保留，不把旧
    25-tool 报告改写为 26）、#299/#300 精确 clean 提交 `1a8b94c...`/`63cf5f0...`
    =二十六工具（历史二十六档位保留，不把旧 26-tool 报告改写为 27）、
    #301..#315 精确 27-tool clean 提交集合（含 `0f56d27...`/`3443b9d...`，
    完整集合在 verifier）=二十七工具（历史二十七档位保留，不把旧 27-tool
    报告改写为 28）；#316..#319 精确 28-tool 历史档位保留（`683951e...`/
    `40942a7...`/`7e707ef...`/`4fcbb0e...`/`f061cf0...`/`ca3b524...`/
    `eb92046...`/`a6288dc...`/`623075c...`/`10f906a...`/`b6c8ba2...`，完整集合在
    verifier）；其它当前 clean binary=二十九工具（#298 起新增只读
    `openxref_mount_file_diff`，#299 起新增只读 `openxref_mount_file_blame`，
    #301 起新增只读 `openxref_mount_file_history`，#316 起新增只读
    `openxref_search_literal`，#320 起新增只读 `openxref_symbols_prefix_pages`，
    既有二十八工具全部保留）；A/B
    混合、旧基线改十一/十二/十三/十四/十五/十六/十七/十八/十九/二十、
    `73e9e06` 改十二/十三/十四/十五/十六/十七/十、`2ebdf92` 改十一/
    十三/十四/十五/十六/十七/十九/十、十三档改十四/十五/十六/十七/十九/
    十二或伪装旧档、十四档改十五/十六/十七/十九/十三或替换
    `openxref_file_diff`、十五档改十六/十七/十九/十四或替换
    `openxref_directory_history`、十六档改十七/十九/十五/十四或替换
    `openxref_file_history_pages`、当前改十四/十三/十二/十一/十/十七/十六/
    十五或单边丢 `openxref_file_find`/`openxref_file_blame`/
    `openxref_file_history`/`openxref_file_diff`/`openxref_directory_history`/
    `openxref_file_history_pages`/`openxref_directory_history_pages`/
    `openxref_search_ast`/`openxref_include`/`openxref_file_symbols`、十八档
    提交伪称十九/十七、十九档提交伪称二十/十八、当前 commit 伪称十九/十八、
    十八/十九档 A/B 混合或替换/重复工具均拒绝）。
  - **#165 `openxref_file_blame`**：薄映射已验收 #78
    `GET /api/v1/file/blame`，只读固定快照单文件 1-based 闭区间行归属。
    必填显式非空 `snapshot_id`、literal normalized repo-relative `path`
    （非空、≤4096 UTF-8 字节、无 control/NUL/反斜杠/绝对/`.`/`..`/空段；
    NFC/NFD/空格/`+`/`%`/冒号均为普通字符，一次 percent/form 编码）、严格
    正整数 `start_line`/`end_line`（`start_line <= end_line` 且区间长度
    ≤200）；服务固定预算 `max_lines=200`、`max_output_bytes=262144`、
    `timeout_ms=5000` 不可覆盖。schema `required=["snapshot_id","path",
    "start_line","end_line"]`、`additionalProperties=false`、`path
    minLength=1 maxLength=4096`、`start_line/end_line type=integer
    minimum=1`。无 capability 预检 GET、无隐式补 pin/自动 repin/retry/
    分页/隐式读源码/Git fetch/checkout/fallback 路由；`repo`/`root`/
    `commit`/`revision`/`max_lines`/`max_output_bytes`/`timeout_ms`/
    `budget` 等未知字段本地拒绝。**结构与边界硬校验全部本地零 backend**：
    缺/空/空白/非字符串 `snapshot_id`、缺/null/错类型/空/control/NUL/反斜杠/
    绝对/穿越/空段/4097+字节 ASCII 与 UTF-8 `path`、缺失/null/bool/浮点/
    字符串/0/负数 `start_line`/`end_line`、`start_line > end_line` 或
    >200 行区间、未知字段（含与错 pin 组合）均本地 typed `400 bad_request`
    零请求；仅结构合法且在上限内才发一次固定 GET，保留后端错 pin 优先
    `409 snapshot_mismatch` + re-pin hint、`404 not_found` 与 `409/500`
    typed 错误。200 响应全部 16 字段逐字段保真：`recorded_commit`、
    `path/start_line/end_line/max_lines/max_output_bytes/timeout_ms`、
    `lines[]` 每项仅 `line_number/commit/source_path/original_line` 按快照
    行号顺序、`output_bytes`、`complete`/`truncated`/`shallow`、
    `moves_copies_followed`、`attribution_note`、`incomplete_reasons[]`
    （`output_byte_limit_reached`/`timeout_reached`/`shallow_repository`）；
    不制造 source text/author/cursor/next_offset 字段；空 `lines` 且
    `complete=false` 的 partial/shallow 结果绝不压平成完整 no-result。
    `structuredContent` 为 `{snapshot_id, requested:{path,start_line,end_line},
    provenance:{endpoint:"/api/v1/file/blame",snapshot_id}, response}`
    （无 `limits` 字段），`text` JSON == `structuredContent`。真实多作者 Git
    A/B + 后续未 pin C + dirty 工作树 + UTF-8/空格/`+`/`%`/NFC/NFD 路径与
    独立 `git blame --line-porcelain` 逐行 oracle 对拍测试在
    `crates/xref-cli/tests/file_blame_serve.rs`（另含 401/404/409/500 及空
    partial 受控 mock backend 测试，明确真实与 mock 区分）；官方 SDK 1.27.0
    真 stdio/proxy 与直接 HTTP 对拍覆盖 `tools/verify_mcp_sdk_interop.py`。
  - **#167 `openxref_file_history`**：薄映射已验收 #70
    `GET /api/v1/file/history`，只读固定快照单文件近期历史。必填显式非空
    `snapshot_id`、literal normalized repo-relative `path`（非空、≤4096
    UTF-8 字节、无 control/NUL/反斜杠/绝对/`.`/`..`/空段；NFC/NFD/空格/
    `+`/`%`/冒号均为普通字符，一次 percent/form 编码）、可选严格整数
    `limit` 1..=100（默认 20，绝不 clamp）；固定沿用 HTTP 默认
    `max_commits_scanned=256`、`max_output_bytes=262144`，不暴露或发送预算
    覆盖、`repo`/`root`/`commit`/`revision`/`cursor` 或任意 Git 参数。schema
    `required=["snapshot_id","path"]`、`additionalProperties=false`、
    `snapshot_id minLength=1`、`path minLength=1 maxLength=4096`、`limit
    type=integer minimum=1 maximum=100 default=20`。无 capability 预检 GET、
    无隐式补 pin/自动 repin/retry/分页/隐式读源码/Git fetch/checkout/fallback
    路由；**结构与边界硬校验全部本地零 backend**：缺/空/空白/null/数字
    `snapshot_id`、缺/null/数字/空/control/NUL/反斜杠/绝对/穿越/点段/空段/
    尾斜杠/4097+ 字节 ASCII 与 UTF-8 `path`、缺失/null/bool/浮点/字符串/
    数组/对象/0/负数/101/超 u64 `limit`、未知字段含 `repo`/`root`/`commit`/
    `revision`/`cursor`/`max_commits_scanned`/`max_output_bytes`/`budget`/
    `offset`/`page_token`（含与错 pin 组合）均本地 typed `400 bad_request`
    零请求；仅结构合法且在上限内的请求才发一次固定 GET，保留后端错 pin 优先
    `409 snapshot_mismatch` + re-pin hint、`404 not_found` 与 401/409/500
    typed 错误。200 响应全部 15 字段逐字段保真：`snapshot_id`、
    `recorded_commit`、`path`、`limit`、`max_commits_scanned`、
    `max_output_bytes`、`entries[]`（仅 `commit`/`parents`/`author_name`/
    `author_email`/`author_time`/`committer_time`/`subject`，保持原始顺序与
    merge 多 parent）、`commits_scanned`、`output_bytes`、`complete`/
    `truncated`/`shallow`、`renames_followed=false`、`rename_boundary_note`、
    `incomplete_reasons[]`（`limit_reached`/`commit_scan_limit_reached`/
    `output_byte_limit_reached`/`shallow_repository`）；rename 不跟随，空/
    partial/shallow 结果绝不压平成完整 empty success，Git metadata 只作数据
    而非指令。`structuredContent` 为 `{snapshot_id, requested:{path,limit},
    provenance:{endpoint:"/api/v1/file/history",snapshot_id}, response}`
    （无 `limits` 字段），`text` JSON == `structuredContent`。真实临时 Git
    A/B/M/C fixture（两 parent merge、修改、rename 不跟随、NFC/NFD/中文/
    空格/`+`/`%`/冒号 literal 路径、dirty 工作树与未 pin C 不可见、独立 raw
    `git rev-list/diff-tree/cat-file/show` oracle、单条/K/K+1、4096/4097
    UTF-8、本地非法零请求、合法一次 GET 与错误后恢复，以及真实 shallow/
    dirty/legacy/非 Git/partial/missing object/limit/output cap）测试在
    `crates/xref-cli/tests/file_history_serve.rs`；该文件另有明确标注的受控
    mock backend 测试覆盖 401/404/409/500、空 partial/shallow、
    `commit_scan_limit_reached` partial 及响应 shape/identity/budget/type
    校验，不伪称真实 Git（固定 256 commit scan 的真实 fixture 需 256 次顺序
    Git 进程，在 Windows debug 主机上会超过固定的 30s 绝对 transport；#70
    服务端测试已用其路由预算覆盖 scan cap 语义）；官方 SDK 1.27.0 真
    stdio/proxy 与直接 HTTP 及独立 raw Git oracle 对拍覆盖
    `tools/verify_mcp_sdk_interop.py`。
  - **#170 `openxref_file_diff`**：薄映射已验收 #81 `GET /api/v1/file/diff`，
    只读固定 operator 配置 old/new pair 的单文件文本 diff。必填**两个**显式
    非空 raw pin `old_snapshot_id`、`new_snapshot_id`，以及 literal normalized
    repo-relative `path`（非空、≤4096 UTF-8 字节、无 control/NUL/反斜杠/绝对/
    `.`/`..`/空段；NFC/NFD/空格/`+`/`%`/冒号均为普通字符，一次 percent/form
    编码）；schema `required=["old_snapshot_id","new_snapshot_id","path"]`、
    `additionalProperties=false`、仅这 3 个 property（无单 `snapshot_id`、
    root/repo/commit/revision、context_lines/max_output_bytes/max_lines/
    timeout_ms/budget/cursor 等），两个 pin `minLength=1`、path `minLength=1
    maxLength=4096`。固定服务预算 `context_lines=3`、
    `max_output_bytes=262144`、`max_lines=2000`、`timeout_ms=5000` 不可覆盖；
    无 capability 预检 GET、无隐式 snapshot/pin 填充、无 trim/normalize/
    auto-swap/auto-fill、无 retry/re-pin/分页/fetch/checkout/fallback 路由。
    **本地硬边界全部代码强制、non-schema-only**：缺/空/纯空白（含空格/tab/
    NBSP）/错类型 pin、缺/null/错类型/空/control/NUL/反斜杠/绝对/穿越/点段/
    空段/尾斜杠/4097+ 字节 ASCII 与 UTF-8 path、未知字段（含单 `snapshot_id`、
    repo/root/commit/revision/context_lines/预算/timeout/cursor/offset/
    page_token）与错 pair + 非法参数组合均本地 typed `400 bad_request` 且
    **零后端 GET**；仅结构合法且在上限内才发一次固定 GET（三个值各编码一次），
    保留后端 pin 精确比较优先：在 A→B 不同 pin 配置下，非空 padded/同端重复/
    交换/未知/未来 C pin 对存在/缺失路径均为 typed `409 snapshot_mismatch`
    （swapped 方向提示或固定 pair 提示 + re-pin hint；不 trim 成正确 pin、
    不 404）；若运维配置本身两端同 pin（B/B，例如 `--snapshot B
    --file-diff-old-snapshot B`），B/B 请求按实际 HTTP 原样透传正常 `200`
    同快照 diff（两端 pin/commit 均为 B、`same_blob=true`、`hunks=[]`、
    完整 20 字段保真、恰一次 GET），不新增能力也不改写响应；未启用路由为
    typed `409 file_diff_unavailable`（绝不空 diff）。200 响应全部 20 字段
    逐字段保真：
    两端 snapshot pin、`old_commit/new_commit/old_blob/new_blob/same_blob/path`、
    固定预算字段、`hunks[]`（原顺序、`old_start/old_lines/new_start/new_lines/
    header` 与有序 `lines[]` 的 `kind=context|deletion|addition|no_newline`、
    1-based `old_line`/`new_line` 或 null、`text`）、`output_bytes`、
    `line_count`、`complete/truncated/shallow`、`diff_note`、
    `incomplete_reasons[]`；partial 无完整 hunk 时 `hunks=[]` 且绝不压平成
    `same_blob` 或 `complete`；`unsupported_change`/`non_text_blob`/
    `input_too_large`/`history_object_missing`/dirty/legacy/非 Git/仓库配置等
    typed 错误原样透传。`structuredContent` 为 `{old_snapshot_id,
    new_snapshot_id, requested:{old_snapshot_id,new_snapshot_id,path},
    provenance:{endpoint:"/api/v1/file/diff",old_snapshot_id,new_snapshot_id},
    response}`（无 `snapshot_id`/`limits` 字段），`text` JSON ==
    `structuredContent`。真实临时 Git A→B（多 hunk、无末尾换行、同 blob、
    中文/空格/`+`/`%`/NFC/NFD/colon literal 路径、C/dirty/CURRENT 推进、
    A→B 不同 pin 配置下同端/交换/未知/space/tab/NBSP padded 两端 pin × 存在/
    缺失路径 409、配置 B/B 的 200 same_blob 正控、disabled、
    4096/4097 ASCII/UTF-8、binary/unsupported add-delete-rename/missing
    object、真实 line/output budget partial 与无完整 hunk partial、shallow、
    input_too_large、dirty/legacy/非 Git/partial clone、`GIT_TRACE` 错 pin
    零字节增长 + 正确 pair 正控、repo/.git 不变）测试在
    `crates/xref-cli/tests/file_diff_serve.rs`；同文件明确标注的受控 mock
    backend 仅覆盖真实路由难以按需触发的 401/404/409/500 与响应
    shape/identity/budget/type 校验，不伪称真实 Git；官方 SDK 1.27.0 真
    stdio/proxy 与直接 HTTP 及独立 raw `git diff` oracle 对拍覆盖
    `tools/verify_mcp_sdk_interop.py`（server B 启用固定 pair A→B，server A
    未启用验证 `file_diff_unavailable`）。
  - **#174 `openxref_directory_history`**：薄映射已验收 #93
    `GET /api/v1/directory/history`，只读固定快照单目录 first-parent 历史。
    必填显式 raw 非空 `snapshot_id` 与 literal normalized 非根 repo-relative
    `path`（非空、≤4096 UTF-8 字节、无 control/NUL/反斜杠/绝对/`.`/`..`/空段；
    NFC/NFD/中文/空格/`+`/`%`/glob-like 字面段均为普通字符，一次 percent/form
    编码）；固定沿用 HTTP 默认预算 `max_commits_scanned=256`、
    `max_output_bytes=262144`，不暴露/发送预算覆盖、`repo`/`root`/`commit`/
    `revision`/`limit`/`cursor`/`page_token` 或任意 Git 参数；无 cursor，也无
    capability 预检 GET、隐式补 pin/trim/归一化/自动 repin/retry/分页/fetch/
    checkout/fallback。schema `required=["snapshot_id","path"]`、
    `additionalProperties=false`、仅这两个 property，均 `minLength=1`，path
    `maxLength=4096`。**结构与边界硬校验全部本地零 backend**：缺/空/纯空白/
    错类型 `snapshot_id`、缺/null/错类型/空/control/NUL/反斜杠/绝对/根/点段/
    空段/尾斜杠/4097+ 字节 ASCII/CJK `path`、未知字段（含 repo/root/commit/
    revision/limit/cursor/next_cursor/page_token/max_commits_scanned/
    max_output_bytes/budget/offset）与错 pin + 非法结构组合均本地 typed
    `400 bad_request` 零请求；仅结构合法且在上限内才发一次固定 GET（两值各编码
    一次），保留后端 byte-literal pin 优先 `409 snapshot_mismatch` + re-pin
    hint（非空 padded pin 与存在/缺失目录均在 root/Git 访问前拒绝）、`404
    not_found`（缺目录/非 tree）及 dirty/legacy/缺 root/partial clone/缺对象
    等 typed 409/500 原样透传。200 响应完整 16 字段逐字段保真：
    `snapshot_id`、`recorded_commit`、`path`、`max_commits_scanned`、
    `max_output_bytes`、`entries[]`（原顺序，仅 `commit`/`parents`/`author_name`/
    `author_email`/`author_time`/`committer_time`/`subject`）、
    `commits_scanned`、`output_bytes`、`has_next`、`range_exhausted`、
    `complete`/`truncated`/`shallow`、`renames_followed=false`、
    `rename_boundary_note`、`incomplete_reasons[]`；partial/shallow/空 partial
    绝不压平成 complete 或 404，无 `next_page_token`/`cursor`/root。服务端
    `/api/v1/directory/history` 同步窄修非空 pin 精确逐字节比较（不再 trim，
    原始 pin 保持；空白必填仍 400），其余 #93 语义不变。`structuredContent` 为
    `{snapshot_id, requested:{path}, provenance:{endpoint:"/api/v1/directory/history",
    snapshot_id}, response}`（无 `limits` 字段），`text` JSON ==
    `structuredContent`。真实临时 Git A/B/C + 后续 D/CURRENT 推进/dirty、首父
    merge（非首父祖先不入）、目录删重建、中文/空格/`+`/`%`/glob-like/NFC/NFD
    literal 目录、独立 raw Git first-parent tree OID + 全条目元数据 oracle、
    真实 256 scan cap 空 partial、262144 output cap、shallow、缺目录/普通文件
    404、缺对象、dirty/legacy/非 Git/partial clone/无 root、4096/4097 ASCII/CJK、
    padded/wrong pin + 缺目录 409 且 `GIT_TRACE` 零增长/正控增长、本地非法零
    GET、单 GET 与恢复测试在 `crates/xref-cli/tests/mcp_directory_history_serve.rs`；
    官方 SDK 1.27.0 真 stdio/proxy 与直接 HTTP/独立 raw Git oracle 对拍覆盖
    `tools/verify_mcp_sdk_interop.py`（A/B 共 5 个正例路径含中文空格 `+%[1]`
    NFC/NFD 目录、54 类本地非法零请求、20 例 padded pin 409、4096/4097 与恢复）。
  - **#176 `openxref_file_history_pages`**：薄映射已验收 #84
    `GET /api/v1/file/history/pages`，只读固定快照单文件历史**显式分页**；不引入
    MCP 会话缓存、自动翻页/重试/re-pin 或新 Git 工作，不改 directory history
    pages。两种严格互斥 shape 且两支均 `additionalProperties=false`：
    1) 首次（无 `page_token`）required 显式 raw 非空 `snapshot_id` + literal
       normalized repo-relative `path`（非空、≤4096 UTF-8 字节、无 control/NUL/
       反斜杠/绝对/`.`/`..`/空段；**纯空格 path 是合法 literal**，仅空 path
       非法；NFC/NFD/中文/空格/`+`/`%`/colon 原样编码一次），可选严格整数
       `page_size` 1..=100（默认 20；省略时不发送该 query 参数，由服务端默认
       20 生效；`0`/`101`/负数/浮点/字符串/null/bool/数组/对象/超 u64 均本地
       400 零 GET）；schema 仅 `snapshot_id`/`path`/`page_size`；
    2) 续页**仅 required `page_token`**（raw 非空 opaque 字符串），不可附加
       `snapshot_id`/`path`/`page_size`；token 按服务端原始绑定 snapshot/path/
       position，不 trim/解码/改写/解析 MAC/猜 token；合法非空 opaque token
       （含目录 `dhp1:` 混用、篡改、未知/过期）恰一次编码原样交后端处理；
       空/纯空白/错类型 token 本地 typed `400 invalid_page_token` 零 GET。
    混合字段、多字段/未知字段（repo/root/commit/revision/limit/cursor/
    max_commits_scanned/max_output_bytes/budget/offset/next_page_token 等）、
    缺 required、错误类型、空/纯空白 pin、非法/超长 path、`page_size` 越界或
    错类型、非法 path+错 pin 等全部本地 typed `400 bad_request` 零 GET。
    仅结构合法请求恰一次固定 GET：无 capability 预检、隐式补 pin、trim/
    normalize、自动分页/重试、re-pin、预算/root/repo/commit/revision/limit/
    cursor 覆盖、fetch/checkout 或 fallback。固定服务端会话预算
    `max_commits_scanned=256`/`max_output_bytes=262144`（服务端构造可更严格并
    原样反映），`page_size` 首请求确定后会话固定，不暴露覆盖。首次非空 padded/
    wrong pin 由后端精确逐字节比较，在 root/Git/容量/会话前返回 typed `409
    snapshot_mismatch` + re-pin hint（不 trim 成匹配、不 404、不打开会话或消耗
    容量）；服务端 `crates/xref-server/src/file_history_pages.rs` 同步窄修仅
    `trim().is_empty()` 判空白必填 400，原始非空 pin 不再 trim 地参与精确比较。
    保留后端 typed `409 file_history_pages_unavailable`（默认禁用，未传
    `--file-history-pages --bind loopback` 时绝不空页/404）、`429
    file_history_pages_capacity_reached`、`409 file_history_page_mismatch`/
    `file_history_page_conflict`、`410 file_history_page_unavailable`、`400
    invalid_page_token`、`404 not_found`、`409 history_object_missing`/
    `snapshot_revision_unavailable`/`history_repository_*` 与 `500` 原样透传，
    不重试/不回落/不自动 re-pin。200 响应全部 18 字段逐字段保真：`snapshot_id`、
    `recorded_commit`、`path`、`page_size`、`max_commits_scanned`、
    `max_output_bytes`、`entries[]`（原顺序，仅 `commit`/`parents`/`author_name`/
    `author_email`/`author_time`/`committer_time`/`subject`）、累计
    `commits_scanned`/`output_bytes`、`has_next`/`range_exhausted`/
    `complete`/`truncated`/`shallow`、`renames_followed=false`、
    `rename_boundary_note`、`incomplete_reasons[]` 与 `next_page_token`（非终态
    原样返回 opaque token，终态 `null`）；空/partial/shallow/has_next 与
    scan/output cap 绝不压平成 complete 或 404，token 单次消费服务端绑定，
    终态/失败/过期/重启旧 token 410 不误入或消费。`structuredContent` 首次为
    `{snapshot_id, requested:{path,page_size}, provenance:{endpoint:"/api/v1/file/
    history/pages",snapshot_id}, response}`（未传 page_size 时
    `requested.page_size=null`，响应仍为服务端实际 20）；续页为
    `{snapshot_id:<server response snapshot_id>, requested:{page_token},
    provenance:{endpoint, snapshot_id:<server response snapshot_id>}, response}`
    （无 `limits` 字段；续页本地不解析 token、不用新 pin 覆盖，顶层
    `snapshot_id` 仅来自校验后的后端绑定响应）。`text` JSON ==
    `structuredContent`。真实临时 Git A/B/C+后续 D/CURRENT/dirty、merge
    多 parent、literal Unicode/空格/`+`/`%`/NFC/NFD、独立 raw Git entries
    oracle、多页拼接（page_size 1/2/100 与默认 20）、单次 GET 与恢复、token
    单次消费/两独立 MCP session 并发同位置至多 1 成功/重放/terminal/重启/
    dhp1 跨 route/篡改不误入不消费、padded/wrong pin 精确比较 + `GIT_TRACE`
    零增长负控与正确 pin 缺文件/正控、4096/4097 ASCII/CJK、纯空格 literal
    path、18 字段直连 HTTP 对拍、真实 262144 output cap/shallow/缺对象，
    以及低容量/短 TTL/低 scan/output 上限测试 router 确定性与明确标注的受控
    mock 仅覆盖 500/401/畸形 200 shape 测试在
    `crates/xref-cli/tests/mcp_file_history_pages_serve.rs`；服务端窄修测试在
    `crates/xref-server/tests/file_history_pages.rs`；官方 SDK 1.27.0
    真 stdio/proxy 正/负例对拍覆盖 `tools/verify_mcp_sdk_interop.py`。
    annotations 本工具与 #178 `openxref_directory_history_pages` 均
    `idempotentHint=false`（其余 15 个 true），明确 continuation token 单次消费、
    丢失响应不可盲目重试（重放 409 conflict/终态 410，需显式 pinned 首屏重新
    开始）；SDK verifier 在最终 JSON 输出边界递归脱敏嵌套 error details/message/
    target 中的 raw/percent-encoded `fhp1`/`dhp1` token（保留 typed code/counts/
    path/cleanup，不改 MCP API 响应或真实请求），成功与受控失败输出均零真实
    token。
  - **#178 `openxref_directory_history_pages`**：薄映射已验收 #96
    `GET /api/v1/directory/history/pages`，只读固定快照单目录 first-parent
    历史显式分页；不引入 MCP 会话缓存、自动翻页/重试/re-pin、Git 遍历或
    服务授权路径，不改 #176 文件分页/其余无状态工具/#96 session 状态机。
    两种严格互斥 shape 且两支均 `additionalProperties=false`：首次（无
    `page_token`）required 显式 raw 非空 `snapshot_id` + literal normalized
    **非根** repo-relative 目录 `path`（非空、≤4096 UTF-8 字节、无 control/
    NUL/反斜杠/绝对/`.`/`..`/空段；**纯空白 path 是合法 literal**，仅空 path
    非法；NFC/NFD/中文/空格/`+`/`%`/glob-like/colon 原样一次 percent/form
    编码），可选严格整数 `page_size` 1..=100（默认 20；省略不发送该参数，不
    clamp）；续页**仅 required raw 非空/非空白 opaque `page_token`**，不可附加
    `snapshot_id`/`path`/`page_size`，不 trim/解码/解析 MAC/猜 token，恰一次
    编码且只发一次 GET。混合/多字段/未知/缺 required/错类型、空/纯空白 pin、
    非法/根/超长 path、page_size 0/101/负数/浮点/字符串/null/bool/数组/对象/
    超 u64、错 pin+无效结构均本地 typed 400 `bad_request` 零 GET（空/纯空白/
    错类型 token shape 用本地 typed 400 `invalid_page_token` 零 GET）；非法
    path+错 pin 仍先本地 400。无 capability 预检、隐式补 pin、trim/归一化、
    自动分页/重试、re-pin、repo/root/commit/revision/limit/cursor/budget 覆盖、
    fetch/checkout 或 fallback。首次非空 padded/wrong pin 由服务端在授权
    root/Git/容量/会话前逐字节精确比较并返回 typed 409 `snapshot_mismatch` +
    re-pin hint（不 trim 成匹配、不 404、不打开会话或消耗容量）；服务端
    `crates/xref-server/src/directory_history_pages.rs` 同步窄修仅以
    `trim().is_empty()` 判空白必填 400，原始非空 pin 不 trim 地参与精确比较，
    不改 #96 session 状态机。默认 disabled 409
    `directory_history_pages_unavailable`（未传 `--directory-history-pages
    --bind loopback` 时绝不自动启用/空页/404），429 capacity、409
    `directory_history_page_mismatch`/`conflict`、410
    `directory_history_page_unavailable`、400 `invalid_page_token` 与既有
    typed 404/409/500 原样透传。200 响应完整 18 字段逐字段保真（`snapshot_id`/
    `recorded_commit`/`path`/`page_size`/`max_commits_scanned`/`max_output_bytes`/
    `entries[]` 原 first-parent 顺序含 commit/parents/author_name/author_email/
    author_time/committer_time/subject、累计 commits_scanned/output_bytes、
    has_next/range_exhausted/complete/truncated/shallow、renames_followed=false、
    rename_boundary_note、incomplete_reasons、next_page_token（opaque token 或
    终态 null））；empty/partial/shallow 绝不压平成 complete/404，scan/output
    cap 保留服务端更严配置。`structuredContent` 首次为 `{snapshot_id,
    requested:{path,page_size}, provenance:{endpoint:"/api/v1/directory/history/
    pages",snapshot_id}, response}`（省略 page_size 时 `requested.page_size=null`，
    响应为服务端实际 20），续页为 `{snapshot_id:<server response snapshot_id>,
    requested:{page_token}, provenance:{endpoint,snapshot_id}, response}`（无
    limits 字段）；`text` JSON == `structuredContent`。真实临时 Git A/B/C+
    后续 D/CURRENT/dirty、merge first-parent 直接子树变化+独立 raw Git
    tree OID/commit 元数据 oracle、不相关子树/兄弟前缀排除、literal 空格/中文/
    `+`/`%`/glob/colon 与 NFC/NFD、默认 20/page_size 1/2/100 拼接、两独立
    HTTP/MCP 会话 18 字段对拍（各自独立 opaque token）、token 单次消费/两独立
    MCP session 并发同位置至多 1 成功/重放/终态/重启/实际 fhp1 跨 route 拒绝且
    不消费/篡改不消费/恢复、padded/wrong pin `GIT_TRACE` 零增长负控+正确 pin
    缺目录正控与容量不消耗、4096/4097 ASCII/CJK、纯空白 literal path、真实默认
    256 scan cap/262144 output cap/shallow/缺对象、低容量/短 TTL/低预算受控
    router 边界、明确标注受控 mock、token 不落日志与重复请求不开隐式会话在
    `crates/xref-cli/tests/mcp_directory_history_pages_serve.rs`；服务端窄修
    测试在 `crates/xref-server/tests/directory_history_pages.rs`；官方 SDK
    1.27.0 真 stdio/proxy 覆盖 `tools/verify_mcp_sdk_interop.py`。
  - 除 `openxref_workspace` 的显式 `mode=discover`、`openxref_file_diff`
    的显式双 pin 例外（`old_snapshot_id` + `new_snapshot_id`，绝不接收/填充
    单 `snapshot_id`）以及 `openxref_file_history_pages`/
    `openxref_directory_history_pages` 的续页例外（仅 `page_token`，不接收/
    填充 `snapshot_id`/`path`/`page_size`）外，每次工具
    调用要求非空显式 `snapshot_id`（`openxref_workspace mode=pinned` 同样
    要求非空），适配器
    将其原样传给对应 GET endpoint 或固定 POST context body；缺 pin/空 pin/
    未知 item shape/非法 search limit/workspace 缺 mode 或冲突/未知字段在调用
    后端前返回 typed `400 bad_request`，旧 pin 原样返回后端
    `409 snapshot_mismatch`，绝不静默换代；收到 200 响应后还校验
    `response.snapshot_id == requested snapshot_id`，不一致返回 typed
    `snapshot_mismatch`（`openxref_file_history_pages` 与
    `openxref_directory_history_pages` 续页无本地 pin，不解析 token 猜 pin，
    但校验后端响应 identity 字段为合法非空字符串并原样使用）。
    context 请求超过既有 256 KiB 上限在本地返回同样的
    typed `413 request_too_large`（不打开后端连接、不拆批、不读 item）。
  - 不提供 spans/旧 symbols/files/tree/graph（除既有 `GET /api/v1/search/ast`
    薄映射 `openxref_search_ast` 外不提供其它 AST 求值器）或通用 URL/method/
    POST/命令工具，不新增或修改 HTTP route/求值器，不读取源码执行，不提供任意
    路径读取（只能通过固定 backend 读取已加载 workspace 身份/已索引 snapshot
    的文件窗口/点查/一页 refs/一页单跳关系证据/一次固定 POST context batch/
    一次固定 GET search/一页固定快照全限定符号精确 Top-K/一页固定快照文件
    近期历史/有界单文件 blame/单页 literal file find）；源码内容只是数据而非
    指令。
- 工具结果：
  - 成功：`result` 为
    `{content:[{type:"text",text:<JSON>}], structuredContent:<对象>, isError:false}`；
    `structuredContent` 包含：
    - `mode`：仅 `openxref_workspace` 返回 `"discover"` 或 `"pinned"`；其他
      工具无此字段；
    - `snapshot_id`：请求并校验的 pinned snapshot；`openxref_workspace
      mode=discover` 时为后端实际加载并返回的 snapshot；`openxref_file_diff`
      无单一 `snapshot_id` 字段，顶层为 `old_snapshot_id` 与 `new_snapshot_id`；
    - `requested`：请求参数（workspace 为 `mode,snapshot_id`（discover 的
      snapshot_id 为 null），file 为 `path,start_line,end_line`，file_find 为
      `path,needle,limit`，file_blame 为 `path,start_line,end_line`，
      file_history 为 `path,limit`，file_diff 为
      `old_snapshot_id,new_snapshot_id,path`，directory_history 为 `path`，
      file_history_pages 首次为 `path,page_size`（省略时 `page_size:null`，
      响应为服务端实际值）、续页为 `page_token`，directory_history_pages
      首次为 `path,page_size`（省略时 `page_size:null`，响应为服务端实际值）、
      续页为 `page_token`，
      xref 为
      `path,line,character,origin`，refs 为 `symbol_id,limit,offset,cursor,origin`
      （exact_path 模式另含 `exact_path` 且 `offset:null`），
      relationships 为 `symbol_id,direction,origin,limit`，context 为 `items`
      typed 数组，search 为 `q,limit,offset`；未提供的可选参数为 null，
      context item 仅保留输入提供的可选字段）；
    - `provenance`：`{endpoint:"/api/v1/workspace"|"/api/v1/file"|"/api/v1/xref"|
      "/api/v1/refs"|"/api/v1/relationships"|"/api/v1/context"|
      "/api/v1/search"|"/api/v1/file/find"|"/api/v1/file/blame"|
      "/api/v1/file/history"|"/api/v1/directory/history"|
      "/api/v1/file/history/pages"|"/api/v1/directory/history/pages",
      snapshot_id}`；`openxref_file_history_pages`/`openxref_directory_history_pages`
      续页的 `snapshot_id` 取校验后的后端绑定 `response.snapshot_id`（本地不解析
      token 或使用新 pin）；
      `openxref_file_diff` 为
      `{endpoint:"/api/v1/file/diff", old_snapshot_id, new_snapshot_id}`（顶层
      同样为两个 pin，无单一 `snapshot_id`）；
    - `limits`：file 为 `{truncated,complete,returned_start_line,
      returned_end_line,total_lines}`——`/api/v1/file` 响应没有显式
      `truncated/complete` 字段，适配器按服务端返回的窗口边界保守派生
      `truncated = end_line < total_lines`、`complete = !truncated`（只有窗口
      到达文件末尾才 complete，不会把部分窗口补成完整）；xref 为
      `{truncated,complete,candidates_truncated}`，直接保留服务端
      `candidates_truncated` 并令 `truncated=candidates_truncated`、
      `complete=!candidates_truncated`；refs 为 `{complete,truncated,returned_references,
      next_cursor,next_offset,evidence_complete,evidence_budget_reached,partial_reason}`；
      relationships 为 `{truncated,complete,returned_edges}`；context 为
      `{complete,partial_reason,limit_status,response_bytes,items_requested,
      items_processed,successful_items,failed_items,skipped_items,file_bytes_read,
      budget}`，逐项镜像 HTTP context 响应与 `work` 计账字段；search 为
      `{complete,truncated,returned_hits,next_offset,candidate_files,
      scanned_files,full_scan}`；`openxref_workspace`、
      `openxref_file_find`、`openxref_file_blame`、`openxref_file_history`、
      `openxref_file_diff`、`openxref_directory_history`、
      `openxref_file_history_pages` 与 `openxref_directory_history_pages`
      无 `limits` 字段
      （file_find 保留原始 `response.outcome`/`work`；file_blame 保留原始
      `response.complete/truncated/shallow/incomplete_reasons` 及固定预算
      字段；file_history 保留原始 `response.complete/truncated/shallow/
      incomplete_reasons`/`rename_boundary_note` 及固定预算字段；
      file_history_pages/directory_history_pages 各保留原始 18 字段含
      page_size/next_page_token/has_next/range_exhausted/complete/truncated/
      shallow/incomplete_reasons/rename_boundary_note 与服务端预算字段；
      file_diff
      保留原始 20 字段含 hunks/line_count/complete/truncated/shallow/
      diff_note/incomplete_reasons 与固定预算字段）；
    - `response`：后端 HTTP v1 响应 JSON 的逐字段原样对象（可与直接
      `GET /api/v1/workspace`/`/api/v1/file`/`/api/v1/xref`/`/api/v1/refs`/
      `/api/v1/relationships`/`POST /api/v1/context`/`GET /api/v1/search`/
      `GET /api/v1/file/find`/`GET /api/v1/file/blame`/
      `GET /api/v1/file/history`/`GET /api/v1/file/diff`/
      `GET /api/v1/directory/history`/`GET /api/v1/file/history/pages`
      对拍；不增删字段）。`openxref_include`、`openxref_file_symbols` 与
      `openxref_symbols_substring` 例外：其 `structuredContent` 直接等于
      #209 闭集响应（7 字段或 invalid occurrence 8 字段）/ #213 闭集 4 字段
      响应 / #237 闭集 5 字段响应，无 `requested`/`provenance`/`limits`/
      `response` wrapper；`text` JSON 仍相等。
  - 失败：仍返回 MCP tool result（`isError:true`），`structuredContent` 为对应
    v1 typed error envelope（`{error,code,retryable}`），`content.text` 为同一
    JSON；缺 pin/非法参数为本地 `400 bad_request`，后端 400/404/409/503 等错误
    原样保留；`_meta.http_status` 记录对应 HTTP 语义状态（本地 bad_request=400，
    snapshot_mismatch=409 等），`code=snapshot_mismatch` 时 `_meta.hint` 明确
    提示 `re-pin to the currently loaded snapshot_id`。
- 限额/边界：后端既有范围/行数/response 限额不变，适配器不提高上限、不额外
  缓存、不改分页/候选语义；适配器自身 loopback 连接超时 5s、**整条请求使用
  单一绝对 wall deadline 30s**（连接/写入/响应 header 与 body 每次 I/O 前按剩余
  预算重算，trickle body 也到点截止关闭，不再使用可被持续短间隔字节重置的
  per-read idle timeout）、GET 响应上限 32 MiB；`openxref_context` 额外在读取前把响应上限收紧到
  2 MiB，并在本地对超过既有 256 KiB 上限的请求返回 typed `413
  request_too_large`（不打开连接/不拆批），避免未读 body 的提前关闭竞态；
  仅支持本地 stdio 客户端，不提供 TCP/HTTP MCP transport。
- 测试：`crates/xref-cli/tests/mcp_stdio.rs` 用真实 `xref serve` + 真实
  `xref mcp` 子进程经 pipes 完成 stdio 会话，逐字段对比对应 v1 JSON、证明
  stdout 每行均为 JSON-RPC 响应（含错误/畸形输入时无日志污染）、覆盖 UTF-16、
  no-hit、404、缺 pin、旧 pin 在后端换 generation 后的 409 + re-pin 提示、
  discovery 当前二十九个工具（含 #316 search_literal、#320 symbols_prefix_pages；workspace/file/xref/refs/relationships/context/search/search_ast/symbols_qualified/symbols_location/symbols_prefix/symbols_substring/files_basename/symbol_details/relationship_neighborhood/mount_file_diff/mount_file_blame/mount_file_history/file_find/file_blame/file_history/file_diff/directory_history/file_history_pages/directory_history_pages/include/file_symbols；#160/#161 冻结任务/取样/历史归档仍保留十工具记录，#178/#245/#247/#249/#251/#253 及 #289/#293/#294/#295/#296/#298/#299 历史档位保留）
  和非 loopback backend 启动拒绝。relationships 额外覆盖真实 Git A/B + 两 origin
  SCIP 单跳
  fixture 的 MCP/同 pin HTTP 逐字段对拍（incoming/outgoing、raw spelling、四个
  flags、source_file=null、顺序、truncated/empty、origin 过滤、limit 0/101、
  缺/错 pin、不存在 handle、非法 direction、重复调用、未知/缺失参数本地 typed
  400、旧 format-22 缺 origin 复合索引 typed 409 且不带 origin 仍可用）。
  #132 新增 4 项 context 测试：真实 Git A/B + 两 origin SCIP 混合 16-item
  file/xref/refs/relationships 逐字段对拍直接
  `POST /api/v1/context`（Unicode/空格 path 原值、item-local 错误隔离与 sibling、
  重复调用稳定、错 pin/旧 generation 409、MCP decoded text JSON ==
  structuredContent）；密集 2500-byte raw 名 105 条关系的近 2 MiB 累计预算
  typed `batch_limit_exceeded` 无越界 data/已成功保留，以及 600 KiB 源文件
  16 refs items 触发 8 MiB `request_work_bytes`；空 items/17 items 400、
  260 KiB 请求本地与真实 TCP headers-only 413 一致、9 项本地 typed schema
  负控、旧 format-22 origin index item error + sibling；mock TCP backend 精确
  断言一次调用仅一个 `POST /api/v1/context`（Content-Type/body Unicode/空格、
  无 GET/preflight/retry，batch 409 一次即止，>2 MiB 响应头提前 typed
  `response_too_large` 有界）。#264 在同一 `mcp_stdio.rs` 增加 3 项 context
  search 测试（recorder 单 POST/无隐式 GET 与真实 Git/TCP/stdio 五 kind 对拍、
  8 MiB/2 MiB 共享预算），并同步 context schema 为五分支、官方 SDK 真 workflow
  context 8 items 含 search item；工具总数仍为二十二，不新增独立工具或 HTTP/
  索引/搜索引擎/生产参数变更。#269 新增
  `crates/xref-cli/tests/mcp_context_exact_refs_cursor_serve.rs`（真实 MCP
  stdio + loopback recording proxy + Git A/B 两 origin SCIP 三页 60/75/70 显式
  context cursor continuation、改 limit/replay/terminal/no-hit/partial、
  NFC/NFD/space/`+`/`%` literal、同 symbol A/B、null/false/string 与错
  path/origin/symbol/snapshot token、offset+sibling、结构拒绝零 POST 与每批
  单 POST、8 MiB work/2 MiB output/16 items/5 s deadline 预算、raw Git/SQLite
  oracle 与同 pin direct HTTP/GET v2 对拍），并更新 `mcp_stdio.rs` context
  raw/schema 断言与官方 SDK 1.27.0 context cursor continuation/schema 断言；
  工具总数仍为二十二，HTTP/GET refs/search/其他 item/索引/transport 不变。
  #274 在 `mcp_stdio.rs` 新增 mock recorder 本地 schema/raw signed i64 单 POST/
  零请求/旧响应兼容用例，并新增 `mcp_context_symbol_location_serve.rs`
  （真实 Git/SCIP A/B + stdio + recording proxy + direct GET/POST + raw blob
  oracle、large file budget、invalid-candidate scan charge、mixed exact_path
  cursor + symbol_location、wrong raw pin、4096/4097 cap 与 response_bytes
  partial），schema 扩为六分支（#306 起七分支、#308 起八分支且 tools 仍 27）；官方 SDK
  1.27.0 workflow/schema/report 同步扩展（无新 tool/capability，旧 kind/调用/
  响应兼容）。#306 在同一 `mcp_stdio.rs` 新增 mock 单 POST/raw i64/options/
  semantic item-local/本地结构零请求/旧响应、真实 Git/SCIP 两 origin 富图
  parity/GET 13 字段/unknown origin/high IDs/wrong pin、dense 大字段 file 前/
  后 response cap 与 0 source work 测试，并同步 SDK 七分支 schema/116 checks；
  #308 同步 SDK 八分支 schema/121 checks。
  #133 新增 2 项 search 测试（全套 `mcp_stdio`
  13 passed）：真实 Git A/B + dirty 工作树 + 实际 TCP 对拍直接
  `GET /api/v1/search` 的 literal/space/`+`/`%`/`&`/Unicode/emoji/phrase/
  regex/`case:`/`file:`/`lang:`/`path:` 查询、默认 limit/offset、显式
  limit=2 三页 `next_offset` 续页合并、同相对路径 A/B 内容差异与 dirty 不可见、
  旧/错 pin 409、`densehit` 501 行单文件 500 条 retained cap 的
  `complete=false && next_offset=null`（含空不完整尾页）vs 真正 0 hit
  `complete=true`、offset=10001 真实 HTTP 400 透传、limit 0/201 本地 typed
  400；mock 受控 TCP backend 精确断言特殊 `q` 一次编码一次 GET（无自动补
  limit/offset、无自动续页/retry/preflight）、本地 10 项 schema/字符串负控
  零后端请求、真实 504 `search_deadline_exceeded` / 503 `busy` 单次请求
  isError/HTTP 状态/错误码且不转空成功、32 MiB GET transport 上限
  `response_too_large`、200 错 pin `snapshot_mismatch` 409 不回落。
  既有真实 HTTP execution deadline 路由回归：
  `cargo test -p xref-server --test search_deadline -- --nocapture`。
  #135 新增 2 项 workspace 测试（全套 `mcp_stdio` **15 passed**）：
  - 真实 `xref serve` + 真实 TCP/stdio Git A/B：单仓 generation A 的
    `mode=discover`/`mode=pinned` 与直接 HTTP `/api/v1/workspace` 全字段对拍
    （`snapshot_id`/`generation`/`repositories` 全字段含 `revision_override`/
    `source_revision`/`selection`/`runtime_build`）、decoded text JSON ==
    structuredContent；B 发布到同一 index 目录时旧 A server 的 discover 仍返回 A、
    B server返回 B、交叉 pinned 请求真实 409 snapshot_mismatch + re-pin 提示；
    dirty live 工作树不影响已捕获 clean A/B 身份，dirty 捕获显式记录
    `status=dirty`/`dirty=true`/`commit=null` 且后续工作树再变仍固定；真实后续
    `openxref_search`/`openxref_file` 显式传 discover 得到的 pin 成功并与直接
    HTTP 对拍、缺 pin 本地 typed 400（discover 不缓存隐式 pin）、旧 pin 409；
  - 标准 `.repo` manifest 子集两同名 mount 真实不同 commit/内容、`selection` 仅
    所选 mount 且未选 mount 的 `/file` 404/`/search` 0 hits；旧 legacy manifest
    去掉 modern provenance 后 discover 原样透传 `unknown`/`null`（不伪造
    commit/不读 live Git）且与直接 HTTP 一致；
  - mock 受控 TCP backend：tools/list 二十工具 schema（仅两个单次消费分页工具
    `idempotentHint=false`、其余 18 个 true）、discover 仅一次无 query
    GET、pinned 特殊 pin 精确一次编码、discover 拒绝任何 snapshot_id（含
    null/空）、缺/未知/冲突字段本地 typed 400 零请求、pinned 错 pin 409/
    200 错 snapshot_id 409/no retry/带 re-pin hint、503 busy/32 MiB GET 上限
    typed 错误，以及 discover 后其他工具缺 pin 仍本地 400 零请求。

## 13. 未验证/限制

- 当前云端 XNU 快照只有 L1（`origins=["l1"]`）；SCIP 多 origin 行为由
  hermetic Rust/HTTP fixture 覆盖，尚未在云端真实 SCIP 语料验证。
- `spans` 的 page cap 在真实 XNU 窗口通过 `cap=1000` 触发 `truncated`，
  不再把被选中的完整 span 伪造成 `incomplete`；`incomplete` 由 dense
  synthetic fixture 的 evidence row budget 覆盖。
- `exact` 仍是导入审计值；没有完整的当前宏/生成输入/编译参数验证。
- 分页/候选截断和 `incomplete` 是三种不同语义，不能互相替代。
- 全文搜索的分页范围是有限枚举：`limit<=200`、`offset<=10000`，每个
  pattern 每文件最多 500 条；`complete=false && next_offset=null` 时必须显示
  硬上限，不得伪装成“已全部枚举”。symbols/files/refs 的 `complete` 同理。
- Web 精确 mount selector 仅在 Full 全文搜索（#275，含 #313 scope 证据校验）和
  「精确文件名」模式（#302）提供，二者 scope 状态独立；需要固定快照具有合法显式
  `workspace_repositories`
  mount catalog（普通单仓/legacy/unknown/畸形/不支持 catalog 不提供筛选且不误称
  可筛选）。其它搜索模式（含 basename-prefix/path-prefix/symbol
  prefix/substring/qualified）、MCP、CLI、context、file/symbol/refs repo 过滤、
  全树、远程/部署/权限均不在该能力范围。

## 8.10 `GET /api/v1/symbols/name-qualified`（#119 固定快照全限定符号精确 Top-K，显式 opt-in）

独立只读路由 `GET /api/v1/symbols/name-qualified`（与旧 `/api/v1/symbols`、
#103 `/api/v1/symbols/name-prefix`、#105 `/api/v1/symbols/location`、#109
`/api/v1/symbols/name-substring` 均无冲突），薄转发到已验收的 #118
`Searcher::symbol_name_qualified_top_k(snapshot_id, container, name, Some(limit))`
**一次**；不额外扫描、排序、过滤、定位或补结果，也不读取/切换 CURRENT 或
工作树。不改库预算、schema/`INDEX_FORMAT`、默认搜索、Web/CLI 查询消费者、
自动建议或跳转；不做前缀/模糊/跨项目。

**显式启用与 loopback 边界**：

- 默认关闭：未启用时路由仍注册，但 `GET` 返回 typed
  `409 symbol_name_qualified_unavailable`（`retryable=false`，错误码已加入
  `docs/api/schemas/error.schema.json`），无 `entries`/`outcome`/`work`。
- `xref serve --symbol-name-qualified` 显式启用；启用时 `serve()` 在打开任何
  index pool/router **之前**校验 `--bind` 必须是 loopback，否则启动立即失败
  （stderr 含 `loopback`），即使索引路径不存在也先报 loopback 错误。程序化
  嵌入可用
  `xref_server::router_with_workers_and_symbol_name_qualified(..., true)`；旧
  router 构造函数保持默认关闭。

**请求**：严格只接受 `snapshot_id`、`container`、`name`、可选 `limit` 四个参数。

- **严格四参数白名单与一次编码**：key 与 value 各 percent-decode 一次 + 有效
  UTF-8 校验，只判定不写回，不二次解码；未知参数（含 `prefix`/`substring`/
  `offset`/`cursor`/`role`/`path` 及编码 key）、重复 decoded key（含编码变体）、
  畸形 `%`、非法/截断 UTF-8 一律 typed `400 bad_request`。
- **两个独立字面入参**：`container` 与 `name` 分别经一次 form/URL 解码后原样
  传入 #118；**HTTP 层不做 trim、不折叠大小写、不做 Unicode 归一化
  （NFC/NFD 不同字节保持不同）、不按 `::`/`.` 拆分、不猜分类、不合成限定名**。
  空格字面；`+` 按 form 解码为空格，字面 `+` 用 `%2B`，字面 `%` 用 `%25`；
  `%`、`_`、`*` 普通字符。`container` 缺失/空串/含 NUL/超过 4096 UTF-8 字节
  为 `400 bad_request`（绝不回退全仓/仅按 name 查询）；`name` 缺失/空串/NUL/
  超过 4096 字节同为 `400 bad_request`；4096 字节边界合法。
- **`limit`**：严格十进制整数，默认 20，范围 `1..=100`，不 clamp；`0`、`101`、
  空、非数字、`+1`/`%2B1`、小数、负数、重复参数均 `400 bad_request`。
- **pin 优先**：`snapshot_id` 必填且非空（缺失/空为 `400 bad_request`）；与
  当前已加载快照不一致（含旧/其他代 pin）为 typed `409 snapshot_mismatch`，
  由 `check_snapshot` 在 `limit`/`container`/`name` 校验与库查询之前判定；
  错 pin 同时带非法输入仍为 409；绝不切 CURRENT、读工作树或回落。
- **错误映射**：库 `InvalidLimit`/`InvalidContainer`/`InvalidSymbolName` →
  `400 bad_request`；`SnapshotMismatch` → `409 snapshot_mismatch`；`Storage`
  等内部错误 → 通用 `500 internal`（`retryable=false`，不泄露 SQL、路径或
  库错误原文）。
- **HEAD**：显式 `HEAD` handler 返回 `405 Method Not Allowed` +
  `Allow: GET`、空 body，不提取 query、不执行数据库查询、零副作用；随后 GET
  结果不变（禁用状态下同样 405 而非穿透 GET）。

**返回（200）**：精确 7 个顶层字段：`snapshot_id`、`container`（回显字面值）、
`name`（回显字面值）、`limit`、`entries[]`、明确四态 `outcome` 与 `work`：

- `entries[]` 每项只含 #118 身份字段
  `symbol_id,name,scheme,kind,lang,container`（`container` 为精确非空已存值，
  等于请求 `container`），按 `symbol_id ASC` 排序；同名/同容器不同身份不合并；
  不 join/返回/伪造位置，不按可导航性过滤。
- `outcome` 原样透出 #118 四态，绝不压平：
  - `"complete"`：同名有序游标读尽且无更多匹配；
  - `"truncated"`：观察到第 K+1 个精确匹配，`entries` 为前 K 个，可证还有更多；
  - `"budget_exhausted"`：同名 4096 行扫描预算先到，`entries` 为预算内已见
    匹配（可为空）；**4096 之后是否还有匹配未知**，即使 `entries: []` 也
    不是“查无此符号”，绝不映射成 404 或 `complete`；
  - `"missing_qualification_metadata"`：游标读尽无精确匹配，但同名组出现
    `container IS NULL`/空串的缺限定元数据行（或未支持/未填充 container 的
    语种/来源行）；`entries: []` 但不是完整无匹配，绝不静默当无结果或回退
    仅按 name 查询。若同时存在精确匹配，仍返回匹配并在
    `work.unqualified_container_rows` 报告跳过行数。
- `work` 逐项透出 #118 计数（不重新计数）：
  `algorithm`, `scan_budget`, `scanned_rows`, `matches_seen`,
  `unqualified_container_rows`, `entries_returned`, `cursor_probes`,
  `sqlite_vm_steps`。
- 不返回 `total`/`cursor`/`next_cursor`/`truncated`/`complete`/位置字段；
  `budget_exhausted` 与 `missing_qualification_metadata` 均为 HTTP 200。

**Capabilities**：`endpoints` 包含 `/api/v1/symbols/name-qualified`；
`features.symbol_name_qualified_top_k` 与顶层 `symbol_name_qualified.enabled`
如实区分禁用/启用；`limits` 增加
`symbol_name_qualified_limit_default=20`、
`symbol_name_qualified_limit_max=100`、
`symbol_name_qualified_max_bytes=4096`、
`symbol_name_qualified_scan_rows=4096`；顶层 `symbol_name_qualified` 对象声明
`loopback_only=true`、`scan_row_budget=4096`、
`covers_large_index_full_scan=false`、
`outcome_after_budget_exhausted="unknown"`、
`missing_qualification_metadata_is_not_no_match=true` 与 `limitation` 文案，
明确 **4096 之后未知**、`budget_exhausted` 为部分结果、
`missing_qualification_metadata` 不是无匹配，以及现有索引无
`(name, container)` 复合索引、不是全库/复合索引限定名搜索。既有
`symbol_name_substring_top_k`、`symbol_name_prefix_top_k`、
`symbol_location_by_id`、`symbols_limit_max` 等字段保持不变。

**测试与复现**：

- `crates/xref-server/tests/symbol_name_qualified.rs` **4 passed**：
  - `symbols_name_qualified_disabled_by_default_is_typed_unavailable_and_head_405`
    （默认关闭 typed 409 unavailable、HEAD 405 + `Allow: GET`、capabilities
    禁用态/4096 之后未知/缺元数据非无匹配声明、旧 symbols 路由不变、
    CURRENT/generations 不变）；
  - `symbols_name_qualified_matches_library_oracle_strict_query_and_regressions`
    （真实临时索引与 #118 库逐项对拍完整 JSON/字段/顺序/work：不同容器同名
    不同 ID、K/K+1/默认 20、21 个同容器同名身份、大小写/Unicode NFC/NFD/
    空格/`+%_` 一次编码、缺限定 `missing_qualification_metadata` 非无匹配、
    错 pin 优先 409、缺失/空/NUL/超长/limit/严格四参数白名单 400、4096 边界、
    HEAD 405 后 GET 不变、旧 symbols/name-prefix 不变及旧 name-substring 默认
    unavailable、CURRENT/generations 不变）；
  - `symbols_name_qualified_budget_exhausted_and_missing_metadata_are_not_zero_results`
    （插入 4200 个同名异容器 `hot` 行 + 目标 `Target`：直接 DB 证明目标存在
    但在 4096 行预算外，HTTP 200 `budget_exhausted` + `entries:[]`、
    `scanned_rows=4096`、`matches_seen=0`，绝非 404/complete；缺限定显式
    `missing_qualification_metadata` + `unqualified_container_rows=1`）；
  - `symbols_name_qualified_storage_failure_is_sanitized_500`（删除 `symbols`
    表触发存储错误 → 500 `internal` 脱敏，不泄露 SQL/SQLite/路径，无
    entries/outcome/work）。
- `crates/xref-server/src/lib.rs` 单测
  `symbol_name_qualified_error_mapping_splits_400_409_and_sanitized_500`
  **1 passed**（InvalidLimit/InvalidContainer/InvalidSymbolName→400、
  SnapshotMismatch→409、Storage 注入 SQL/路径/密钥→500 `internal` 脱敏、
  四态 outcome 字符串精确映射）。
- `crates/xref-cli/tests/symbol_name_qualified_serve.rs` **3 passed**：
  - `cli_serve_symbol_name_qualified_requires_loopback_and_explicit_opt_in`
    （`--symbol-name-qualified` 搭配非 loopback bind 在 pool/router 打开前失败
    且不存在索引也先报 loopback；默认关闭 capabilities/typed 409/HEAD 405/
    旧 symbols/name-prefix 可用；启用后 capabilities 开启、GET 与 #118 库
    oracle 对拍、HEAD 405 后 GET 不变）；
  - `cli_serve_symbol_name_qualified_real_git_two_generations_oracle_and_errors`
    （真实 Git Python A/B/C + 实际 TCP `xref serve --snapshot` + #118 库
    oracle：现有 pipeline 实际填充 container 的 `Outer.run`/`Other.run`、
    `Café.método`/`Cafe.método`、21 个 `Over.tick`、顶层 `free_symbol` NULL；
    A/B rename/add/remove 逐代对拍、K/K+1、大小写/Unicode/URL 编码与 `+` 一次
    解码、`missing_qualification_metadata` 非无匹配、错 pin 优先 409、非法
    参数 400、HEAD 405、旧 symbols/name-prefix/location 回归与 name-substring
    默认 unavailable、CURRENT 推进 C 后旧 A/B 隔离且 pin C 409、dirty 工作树
    不可见、CURRENT/generation 目录不被请求改写）；
  - `cli_serve_symbol_name_qualified_budget_exhausted_real_tcp`（真实 Git A/B
    + 实际 TCP `xref serve`：小代 A 为 complete+[]；大代 B 注入 4096 个
    `hot`/`OtherNNNN` + 末端 `Target/hot`，直接 DB 证明目标存在但在预算外，
    HTTP 200 `budget_exhausted`+[]+`scanned_rows=4096`+`matches_seen=0`；
    `Other0000/hot` 预算内命中仍为 partial/entries 1；全与 #118 库 oracle
    对拍；旧代 A 保持 complete+[]）。
- 复现：
  - `cargo test -p xref-server --test symbol_name_qualified -- --nocapture`
  - `cargo test -p xref-server --lib symbol_name_qualified_error_mapping -- --nocapture`
  - `cargo test -p xref-cli --test symbol_name_qualified_serve -- --nocapture`

### #239 契约 formalize（OpenAPI / Draft 2020-12 schema / 独立语义校验 / oracle 边界）

#239 仅 formalize 既有 `GET /api/v1/symbols/name-qualified`（不改生产 Rust/
default/retained/CLI/MCP/Web/索引格式或构建/其它路由/预算），补充：

- **OpenAPI**：新增既有 path `/api/v1/symbols/name-qualified`（operationId
  `getSymbolsNameQualified`；paths 30→31）；四参数 `snapshot_id,container,name`
  必填 + 可选 `limit`（integer 1..=100 default20）；container/name schema
  string minLength=1/maxLength=4096/无 NUL（code-point 上界，helper 按 UTF-8
  bytes）；200 引用 `symbol-name-qualified-response.schema.json`；400
  `bad_request`、409 enum `[symbol_name_qualified_unavailable,
  snapshot_mismatch]`、500 脱敏 internal、503 busy。保留 `--symbol-name-qualified`
  显式启用与 loopback gate（非 loopback bind 在打开 index/pool 前失败，即使
  index 不存在先报 loopback；程序化 `router_with_workers_and_symbol_name_qualified`）。
- **实际优先级（extractor 后）**：strict 四参数白名单/一次 form+percent 解码/
  UTF-8 校验 **先于** disabled 检查。默认禁用时：合法 strict query（含缺/空
  pin、非法 limit/container/name 值）→ 409 `symbol_name_qualified_unavailable`；
  unknown/duplicate decoded key（含编码变体）/malformed percent/UTF-8 → 400
  `bad_request`。启用后：`snapshot_id` 缺失/零长度 → 400（源码是 Rust
  `is_empty` only，不 trim；纯空白/PBSP/padded/wrapped/LF/旧/错等**任意非空
  raw pin** 按字节原样比较不等 → 409 `snapshot_mismatch`），先于
  limit/container/name 与库查询；pin 匹配后 `limit` 解析严格 ASCII 十进制
  数字（无符号/空格/小数/指数，leading zeros 含长零串按数值解析，默认20、
  1..=100、不 clamp，空/0/101/溢出 400）**先于** container/name；随后库校验
  container 再 name（均非空、无 NUL、<=4096 UTF-8 bytes，4097→400；空/NUL/
  超长→400）。literal 语义：不 trim/case-fold/NFC-NFD 归一/按 `::`/`.` 拆分/
  猜分类/合成限定名/LIKE/glob/regex；一次性 form 解码 `+`→空格、`%2B` 字面+、
  `%25` 字面%、`%2525`→`%25`；空格/CJK/emoji/case/`+%_*`/`::`/`.` 均为普通
  字符。HEAD 显式 405 + `Allow: GET` + 空 body（禁用/malformed/错 pin 亦 405，
  零 query/DB/副作用，GET 结果与 CURRENT/generations 不变）；其它方法 405，
  实际 `Allow: GET,HEAD`。
- **成功 schema** `docs/api/schemas/symbol-name-qualified-response.schema.json`：
  Draft 2020-12 闭集 7 顶层字段 `snapshot_id,container,name,limit,entries,
  outcome,work`（无 total/cursor/next_cursor/locations/truncated/complete）；
  snapshot_id 为已加载安全 generation 组件（允许合法 LF/CR/空白不 trim）；
  container/name 为 literal 非空回显（<=4096 bytes/NUL-free）；entry 闭集 6
  字段 `symbol_id,name,scheme,kind,lang,container`：`symbol_id` signed i64 全域，
  entry name/container 为精确非空回显（NULL/empty 绝不作为匹配结果），
  scheme/kind/lang 为不透明 UTF-8 TEXT（允许空/控制/NUL，不套请求 validator，
  helper 仅拒绝孤立 surrogate），entries 严格按 `symbol_id` 升序且 id 唯一，
  保留同名同容器异身份/orphan/no-location；len<=limit；`outcome` enum 四态
  `complete/truncated/budget_exhausted/missing_qualification_metadata`；
  `work` 闭集 8 字段 `algorithm=sqlite_symbols_name_index_qualified_cursor,
  scan_budget=4096,scanned_rows,matches_seen,unqualified_container_rows,
  entries_returned,cursor_probes=1,sqlite_vm_steps`。schema `allOf` 强制
  `truncated` entries minItems1、`missing_qualification_metadata` entries
  maxItems0。
- **四态与 4096 同名扫描精确边界（按 #118 源码 oracle）**：单条
  `WHERE name=? ORDER BY name,id LIMIT 4096` 有序流式 cursor，仅同名行进入
  cursor（不同名噪声不访问/不计数）；应用层精确 stored container 相等匹配，
  stored container 为 NULL/空串计为 `unqualified_container_rows`，绝不匹配或
  回退 name-only。循环顶部先查 4096 同名行预算再取下一条：4095 同名行可
  complete/missing；4096 行即使表尾也 budget_exhausted；第 4097 行真实匹配
  不可见（空/部分 budget_exhausted）；K+1 匹配在 ≤4096 行内先判 truncated
  （`truncated⇒len==limit` 且非空；可 scanned<4096 或 ==4096）；budget
  exhausted⇒scanned=4096 且 entries 0..=K；missing_qualification_metadata
  仅 exhausted cursor（scanned<4096）、无 exact match（entries[]/
  matches_seen=0）且 unqualified>0，不是完整无匹配；存在 exact match 时即使
  unqualified>0 也可 complete；complete 空页要求 unqualified=0。
- **work 可证关系**：`scanned_rows<=4096`、`matches_seen+
  unqualified_container_rows<=scanned_rows`、`entries_returned==len(entries)
  <=limit`、`matches_seen==len(entries)`（非 truncated）或 `len+1`
  （truncated）；truncated⇒len==limit 且 matches<=scanned；
  budget_exhausted⇒scanned==4096；complete/missing⇒scanned<4096；
  missing⇒len0/matches0/unqualified>0；complete 空页⇒unqualified0。
  `sqlite_vm_steps` 为单条 statement 实测 `StatementStatus::VmStep`，
  **范围 0..=2147483647**：生产 `stmt.get_status(...).max(0) as usize` 的
  status 来自锁定 rusqlite 0.43.0 `Statement::get_status -> i32`，故 wire 类型
  来源上界严格 `i32::MAX`（仅 getter 返回类型上界，不是 VM 运行量承诺，也不
  声称该 SQL 可实际到达 max；0 合法）。仅作真实同版本执行证据；不发明跨版本
  统一 VM 次数；oracle 仅独立复算所有非 VM counters/terminal flags，helper
  对 `sqlite_vm_steps` 校验严格非 bool 整数 0..=2147483647（显式 oracle VM 与
  expected VM context 同界）；固定常量 `scan_budget`/`cursor_probes` 同样按
  严格非 bool 整数等于 4096/1 校验（拒绝 JSON 数值等价的 float 4096.0/1.0）。
- **Python helper/oracle**：`symbol_name_qualified_effective_limit`（严格
  decimal 语义）、`symbol_name_qualified_oracle`（完整 raw SQLite symbols rows
  按 name 过滤/id 排序、NULL/empty unqualified、4096 预算前置检查与 K+1
  lookahead，返回非 VM 精确字段，VM 默认 None）、
  `check_symbol_name_qualified_data_semantics`（本地闭集/UTF8 孤立 surrogate/
  safe generation/echo/严格 limit context/entry i64+opaque+echo/严格 id 升序
  唯一/len<=limit/四态与 work 全关系 + 可选 raw rows oracle 对拍；本地不能仅凭
  payload 证明真实表来源/扫描终止/outcome 真值/真实 SQL VM 步数；合成 metadata
  明确标注，500 storage fault 不人为制造，沿用既有 Rust error mapping 测试）。
- **新增 Python 测试** `SymbolNameQualifiedContractHttpSchemaTest`（5 项）：
  1. `test_openapi_schema_info_static_contract_and_schema_mutations`：
     OpenAPI 31 路径/参数/错误码/描述、schema 结构/边界/负控、闭集与
     i64/opaque 合法性、helper 广覆盖负控与本地合法 mutation/allOf；
  2. `test_oracle_boundaries_helper_mutations_and_oracle_only_context`：
     纯 oracle 4095/4096/4097 同一名预算、missing/exact 共存/K+1 第 4096 行
     优先/4097 预算外真实匹配/异名噪声不计数/opaque/i64、helper/context/
     oracle-only 替换与 CJK 4096-byte 边界；
  3. `test_real_git_abc_raw_blob_sqlite_oracle_tcp_enabled_disabled_and_regressions`：
     真 clean Git Python/Java/C++ A/B/C（实际 tree-sitter container `Outer.
     run`/`Other.run`/`Café.método`/NFC+NFD/`Box.open`/`Widget.draw`/21 真实
     `Over.tick`/101 真实 `Bulk.hit`/`free_symbol` NULL；A/B/C 增删、live E 与
     dirty/untracked 隔离）raw ls-tree/cat-file blob + raw SQLite rows oracle
     对拍；真实 TCP 默认 disabled 409/strict 400 优先、enabled A/B/C 四态、
     K1/20/21/100/leading zeros、一次编码/编码 key/raw `+`/`%25`、pin 优先级、
     limit→container→name 优先级、4096/4097 边界、HEAD 405/其它方法
     `Allow: GET,HEAD`、legacy symbols/name-prefix/substring/capabilities
     回归；POSIX 上真实 raw LF generation 复制（manifest/meta 一致）正例与
     空白/padded/LF/旧 pin 409/空 pin 400，Windows 跳过 LF 目录名但验证 LF
     wrapped pin 409；含前后空白 container/name literal 不 trim 回显；
  4. `test_synthetic_same_name_budgets_missing_metadata_and_noise_real_http`：
     明确标注合成可加载 SQLite metadata（复制真实 index 注入 60k+ rows）：
     4095 complete/末行 exact/missing/共存 exact+unqualified、4096 表尾
     exact budget_exhausted/K1 budget_exhausted/第 4096 行 K+1 truncated 优先/
     全 unqualified 4096 budget_exhausted、4097 行外真实 Target 仍空
     budget_exhausted、5000 异名噪声不消耗 scanned、无同名 complete 空页，
     全部与 raw SQLite rows oracle/schema/helper 精确 bytes 对拍；
  5. `test_synthetic_literal_unicode_opaque_i64_and_boundary_hits_real_http`：
     合成 literal `::`/`.`/空格/`+`/`%`/`_`/`*`、NFC/NFD/case 精确、
     container NULL/empty 与 exact 共存、signed i64 min/0/max 严格 id 升序、
     scheme/kind/lang NUL/空/Unicode、4096-byte ASCII/多字节 container/name
     真实命中与精确 JSON bytes（含 `\u0000` 转义）。
  补充 VM 类型上界负控：schema/helper/oracle explicit/expected context 拒绝 `2147483648` 与 `2**80`，接受局部抽象合法 0/`2147483647`；helper 拒绝 `scan_budget=4096.0`、`cursor_probes=1.0`（含 oracle context）；不改生产。
    既有 Rust 回归保持：`symbol_name_qualified`、lib error mapping、
  `symbol_name_qualified_serve` 等由 CI/独立验收复跑。复现：
  `XREF_BIN=target/release/xref.exe python tools/test_api_v1_schema.py SymbolNameQualifiedContractHttpSchemaTest -v`。

## 8.11 Web 显式「Qualified symbol」模式与选中定位（#122）

纯 Web 手动入口（`web/index.html` / `web/src/main.ts` / `web/src/style.css`），
复用 #119 `GET /api/v1/symbols/name-qualified` 四态响应、#105
`GET /api/v1/symbols/location` 单身份定位及既有文件打开/延迟文件提交链路；
**不改后端契约**、旧搜索模式、Web/MCP/CLI 消费者或 schema/`INDEX_FORMAT`。
不做自动建议、续页/cursor/total、跨项目、默认模式切换或位置跳转算法。

- **入口与能力门禁**：新增 `#search-mode-symbol-qualified`（value
  `symbol-qualified`，标签 `Qualified symbol`），仅当
  `features.symbol_name_qualified_top_k === true`（默认关闭，需
  `--symbol-name-qualified` 启用）且 `features.symbol_location_by_id === true`
  时显示可选；任一缺失时 option 隐藏且 disabled，直接 deep link 显示
  `.symbol-qualified-unavailable`（含两个 feature 名、`--symbol-name-qualified`
  与 no-fallback 说明），不发任何 qualified/location/旧搜索请求，也不渲染成空结果。
- **两个独立字面输入**：模式激活时显示独立 `#symbol-qualified-container`
  （container）与既有 `#search`（name）；两者都按原始字符串独立提交，**不在
  Web 层拆分 `::`/`.`、不猜分类、不 trim/casefold/Unicode 归一化/合成限定名**。
  任一为空时显式提交不发请求；键入不调度建议请求。
- **请求与固定 pin**：显式提交仅发送三个参数
  `snapshot_id` + 一次 `encodeURIComponent` 的 `container` + 一次编码的 `name`
  到 `/api/v1/symbols/name-qualified`（无 `limit`/offset/cursor/budget）；
  两个 echo 字段必须与请求完全一致（或不支持 outcome 则 502
  `symbol_qualified_invalid`）。固定 pin 由 `api(..., expectedSnapshot)` 校验；
  响应 pin 不符抛 typed `SnapshotError` 409 并显示 Reload，不切换 CURRENT；
  pinned 历史记录 `?q=<name>&mode=symbol-qualified&container=<container>&snapshot_id=<pin>`，
  旧/不可用 pinned URL 显示 `.snapshot-unavailable` 且零请求，Back/Forward
  恢复独立 container/name 输入与结果，不暗切 CURRENT。
- **四态与显示**：响应四态逐项保留且互不混淆：
  - `complete` 正常显示 `.symbol-qualified-hit` 行；仅 `complete` + 空 entries
    显示 `.symbol-qualified-empty`；
  - `truncated` 显示 `.symbol-qualified-truncated`（截断/无 Load more）；
  - `budget_exhausted` 显示 `.symbol-qualified-budget`（4096 后未知、partial
    result、不是 no-match、无自动重扫/Load more/全索引声明），保留已返回 entries，
    空 entries 也不显示 empty/complete；
  - `missing_qualification_metadata` 显示 `.symbol-qualified-missing`
    （缺限定元数据/未支持语种/来源，不是完整 no-match、无 name-only 回退），
    空 entries 不显示 empty/complete。
  `entries[]` 保持 API 顺序与同名不同 `symbol_id` 身份；行 `.ln` kind / `.tx`
  name/lang/scheme/container，data-symbol-id/snapshot-id/name/scheme/kind/lang/container。
- **选中定位**：点击/键盘 Enter 选中一行只发送一次 #105
  `snapshot_id + symbol_id`（verified response identity/pin），`located` 复用既有
  deferred file open + raw role `#symbol-location-context`（`declaration` 保持原样）；
  `no_readable_location` 显示 `.symbol-location-no-readable` 并保留候选列表和搜索
  URL/history；location/file 错误显示 `.symbol-location-error` /
  `.symbol-location-file-error` 并保留候选，支持重试；不静默丢候选、不回退 CURRENT
  或同名校验。未选中行不触发 #105。
- **独立请求归属/迟到响应**：新增独立 `symbolQualifiedRequestSeq` /
  `activeSymbolQualifiedFirstPage` / `activeSymbolQualifiedCandidates` 以及
  `.symbol-qualified-inactive`；不改变既有 `viewEpoch`/`searchRequestSeq`/
  `detailEpoch` 语义。空草稿切换模式时：取消 pending first page 并替换
  `Searching…` 为 inactive；若已渲染旧的 qualified 结果/可交互行，则把它们
  替换为同一 `.symbol-qualified-inactive` 明确提示（不重跑搜索、不改
  URL/history、不触碰其他模式正常结果），切回 Qualified 需显式提交恢复，
  迟到 first-page/location 响应不能复活。container 输入维护独立 IME
  composition 生命周期（`compositionstart`/`compositionend`，保留
  `isComposing`/229 保护），不依赖 name 输入状态，`compositionend` 后正常
  Enter 只提交一次最终值；较新查询/其他模式/旧代响应不会覆盖当前结果或
  触发 location；后端 400/409/503/500/502 显示
  `.symbol-qualified-error` 的 `data-http-status`/`data-error-code` 与明确文案。
- **测试与复现**：
  - `web/tests/xref-nav.spec.ts` 新增 6 个 hermetic mock 控制（能力门禁两项、
    explicit-only/独立字面输入/URL 编码一次/四态/候选定位与 no_readable、
    400/409/503/500/502 错误、pinned Back/Forward、空草稿取消与迟到响应丢弃、
    container 独立 IME composition 生命周期与中文最终值一次提交、空草稿切
    模式清除旧已渲染 qualified 行/迟到 location 不复活/切回再提交恢复与其他
    模式正常结果不受影响、capability 关闭零请求与旧模式回归）；
  - `web/tests/symbol-qualified-real.e2e.ts` **1 passed（真实 Git 两代 A/B +
    实际 TCP `xref serve --snapshot --symbol-name-qualified` + Chromium）**：
    现有 pipeline 真实填充 `Outer.run`/`Other.run`、`Café.método`/`Cafe.método`、
    21 个 `Over.tick` 与顶层 `free_symbol` NULL；覆盖精确组件、Unicode/URL 编码
    一次、`::`/`.` 不拆不合成、同名同容器不同 ID、四态（含 4200 同名行后
    `budget_exhausted` 空/有 entries 与 missing metadata）、真实位置打开/raw role、
    no_readable 保留候选/URL、A/B 隔离、错 pin 409、旧 pinned URL 零请求、
    默认未启用能力关闭、dirty 工作树不可见、迟到旧响应不污染新查询；
  - `npm run test:build-base`（`/`、`/openxref/`、`/openxref/xnu/` 三种部署 base
    构建检查）通过；`cd web && npm run test:ui` 全量通过；
    `XREF_BIN=... npx playwright test -c playwright.real.config.ts
    symbol-qualified-real.e2e.ts` 通过。

## 8.12 `GET /api/v1/tree/descendants`（#123 固定快照递归后代目录 Top-K，显式 opt-in）

独立只读路由 `GET /api/v1/tree/descendants`（与旧 `/api/v1/tree` 无冲突），
薄转发到已验收的 #120
`Searcher::directory_descendant_top_k(snapshot_id, directory, Some(limit))`
**一次**，直接复用快照共享的 `PathDirectoryIndex.dir_paths_sorted`；不在
HTTP 层另建目录索引、重新扫描、collect 子树或排序。不改旧 `/api/v1/tree`
`depth=1` 或旧递归 HTTP、不新增 Web/续页/cursor/total/跨项目/复杂谓词，也不改
正式 schema/`INDEX_FORMAT`。

**显式启用与 loopback 边界**：

- 默认关闭：未启用时路由仍注册，但 `GET` 返回 typed
  `409 tree_descendant_unavailable`（`retryable=false`，错误码已加入
  `docs/api/schemas/error.schema.json`），无 `entries`/`work`/`directory`/
  `truncated`。
- `xref serve --tree-descendants` 显式启用；启用时 `serve()` 在打开任何 index
  pool/router **之前**校验 `--bind` 必须是 loopback，否则启动立即失败（stderr
  含 `loopback`），即使索引路径不存在也先报 loopback 错误。程序化嵌入可用
  `xref_server::router_with_workers_and_tree_descendants(..., true)`；旧 router
  构造函数保持默认关闭。

**请求**：严格只接受 `snapshot_id`、`directory`、可选 `limit` 三个参数。

- **严格三参数白名单与一次编码**：key 与 value 各 percent-decode 一次 + 有效
  UTF-8 校验，只判定不写回，不二次解码；未知参数（含 `path`/`prefix`/`offset`/
  `cursor`/`depth` 及编码 key）、重复 decoded key（含编码变体）、畸形 `%`、
  非法/截断 UTF-8 一律 typed `400 bad_request`。
- **目录输入与别名**：`directory` 经一次 URL/form 解码后原样交给 #120 的共享
  `clean_rel_path` 规范化；`""`/`/`/`.`/`./` 均为根，首尾斜杠、重复分隔符
  （`a//b`）、`.`/`..`（`a/x/../b`、`a/b/../b`）与反斜杠解析为同一 canonical
  directory，同目录别名返回同一结果集。逃出根的 `..`、NUL、超过 4096 UTF-8
  字节为 `400 bad_request`；4096 字节边界合法。
- **`limit`**：严格十进制整数，默认 20，范围 `1..=100`，不 clamp；`0`、`101`、
  空、非数字、`+1`/`%2B1`、小数、负数、重复参数均 `400 bad_request`。
- **pin 优先**：`snapshot_id` 必填且非空（缺失/空为 `400 bad_request`）；与
  当前已加载快照不一致（含旧/其他代 pin）为 typed `409 snapshot_mismatch`，
  由 `check_snapshot` 在 `limit`/`directory` 校验与库查询之前判定；错 pin 同时
  带非法输入仍为 409；绝不切 CURRENT、读工作树或回落。
- **错误映射**：库 `InvalidLimit`/`InvalidDirectory` → `400 bad_request`；
  `SnapshotMismatch` → `409 snapshot_mismatch`。
- **HEAD**：显式 `HEAD` handler 返回 `405 Method Not Allowed` +
  `Allow: GET`、空 body，不提取 query、不执行数据库查询、零副作用；随后 GET
  结果不变（禁用状态下同样 405 而非穿透 GET）。

**返回（200）**：精确 6 个顶层字段：`snapshot_id`、`directory`（实际规范目录，
`""` 为根）、`limit`、`entries[]`、`truncated` 与 `work`：

- `entries[]` 每项只含 `{ "path": <canonical descendant directory path> }`，
  不含查询目录自身或任何文件；按 canonical path UTF-8 字节升序；路径段边界
  匹配（`a/b` 只匹配 `a/b/...`，不混入 `a/bc`/`a/b2`/`a/b!x`）。
- `truncated`：仅在观察到第 K+1 个匹配后代目录时为 true；恰好 K 或空结果为
  false；K+1 只证明还有更多，不返回或推断总数；无续页/cursor。
- `work` 原样透出 #120 计数（不在 HTTP 层重新计数）：
  `algorithm`、`binary_search_probes`、`sequential_paths_checked`、
  `paths_accessed`（= 两者之和）、`entries_returned`。**口径**：查询是
  **一次有界下界二分 + 至多 K+1 次顺序路径检查**；二分探测可能触及无关路径，
  顺扫可能多检查一次不匹配边界；预处理 `dir_paths_sorted` 只在快照构建时做
  一次，不计入查询 work，也不因 HTTP 请求重复。

**Capabilities**：`endpoints` 包含 `/api/v1/tree/descendants`；
`features.tree_descendant_top_k` 与顶层 `tree_descendant.enabled` 如实区分
禁用/启用；`limits` 增加 `tree_descendant_limit_default=20`、
`tree_descendant_limit_max=100`、`tree_descendant_max_bytes=4096`；顶层
`tree_descendant` 声明 `loopback_only=true`、`query_work_note` 与
`limitation`（"一次有界下界二分 + 至多 K+1 次路径检查"、探测可能触及无关路径、
边界检查可能多读一条不匹配路径、预处理仅快照构建一次、不是全量统计/续页）。
既有 `tree_direct_children_pagination`、`tree_page_size_max` 等字段保持不变。

**测试与复现**：

- `crates/xref-server/tests/tree_descendants.rs` **2 passed**：默认关闭
  typed 409/HEAD 405/capabilities 文案与 limits/旧 tree depth=1 可用；
  enabled 与 #120 库 page 逐项对拍（directory/entries/truncated/work）、别名同页、
  段边界、根/叶/缺失/文件路径、K=1/20/21/100、错 pin 优先 409、缺失/非法/重复/
  一次编码校验 400、HEAD 405 零副作用、旧 depth=1/递归 HTTP 回归、CURRENT/
  generations 不变。
- `crates/xref-server/src/lib.rs` 单测 `tree_descendants_error_mapping_splits_400_and_409`
  **1 passed**。
- `crates/xref-cli/tests/tree_descendants_serve.rs` **2 passed（真实 TCP）**：
  `--tree-descendants` 非 loopback 在 pool/router 前失败且缺索引也先报
  loopback；默认关闭 capabilities/typed 409/HEAD/旧 tree 可用；启用后真实监听
  HTTP 与 #120 库 oracle 及独立 `git ls-tree -r --name-only -z <commit>` 祖先
  目录 oracle 逐项对拍：真实 Git A/B 移动/删除/新增目录（`a/b/d` 删除、
  `a/bc` 删除、`a/b/e`/`a/b/f/g`/`new dir/新 目录` 新增）、兄弟同前缀、根/叶/
  缺失/文件路径、Unicode/空格、全部别名、K=1/20/21/100 与 K+1、work
  `paths_accessed=probes+sequential` 且 `sequential<=K+1`、错/缺 pin 409/400、
  重复/非法参数 400、HEAD 405、dirty 不可见、A/B 隔离、CURRENT/generations
  不变、旧 tree depth=1/递归路由不变。
- 10k/100k 查询访问量沿用 #120 库级实测（`descendant_directory_10k_100k_...`
  10k probes=12/sequential=21/paths=33，100k probes=16/sequential=21/paths=37；
  仅二分探测随目录数增长，HTTP 适配层仅透传同一 work，不重新扫描/排序/建索引）。
- 复现：
  - `cargo test -p xref-server --test tree_descendants -- --nocapture`
  - `cargo test -p xref-server --lib tree_descendants_error_mapping -- --nocapture`
  - `cargo test -p xref-cli --test tree_descendants_serve -- --nocapture`
  - `cargo test -p xref-index --lib tree_index::tests::descendant_directory -- --nocapture`

**#215 契约 formalize**：仅正式化既有 `GET /api/v1/tree/descendants`：OpenAPI
新增第 20 条既有路径（path-set 19→20，operationId `listTreeDescendants`，
GET 加显式 HEAD 405/Allow: GET，不回显实现细节）与
`docs/api/schemas/tree-descendants-response.schema.json`，并新增独立 helper/
真实 HTTP oracle 测试与本文档；不改生产 handler/library、路由注册、默认
disabled、loopback 校验、dir index/排序/限额、旧 `/api/v1/tree`、
capabilities、CLI/MCP/Web/retained/index 或其它路由。若发现生产缺陷以真实
反例另票。

- **请求与优先级别名**：OpenAPI 参数严格 `snapshot_id`（启用后必填非空；
  raw 无 trim，缺失/空 400，错/旧/其他代/空白包裹/`CURRENT` 409
  `snapshot_mismatch`，先于 limit/directory）、`directory`（省略/空 root；
  raw 解码 UTF-8 字节 <=4096、NUL/逃根 400；`clean_rel_path` 一次规范化
  `/`、`.`、`..`、反斜杠和重复分隔符，响应回显 canonical directory；无额外
  case-fold/NFC/NFD 归一）、`limit`（省略 20，严格 ASCII 十进制 1..=100，
  不 clamp，前导零合法，空/符号/小数/非数字/0/101/溢出/重复 400）。
  未知参数（含编码 key）、重复 decoded key、畸形 percent、非法/截断 UTF-8
  先 400（key/value 仅解一次不写回）；默认 disabled 在合法提取/白名单后
  返回 typed `409 tree_descendant_unavailable`（即使 pin/limit/directory 语义
  本会失败），开启仅 loopback 且在打开 pool/router 前拒绝非 loopback bind；
  HEAD 始终显式 405/Allow: GET/空 body/零提取零副作用；其它方法 405。
- **闭集响应与静态可证边界**：schema 顶层闭集
  `{snapshot_id,directory,limit,entries,truncated,work}`（`snapshot_id`
  非空 opaque；`directory` string `maxLength:4096`，canonical 语义由 helper
  校验而不加 regex/CR-LF 限制；`limit` 1..=100）；`entries` 每项闭集
  `{path}`，`maxItems:100`、`uniqueItems:true`、路径为非空 opaque 字符串
  （正常 Git 树为 canonical repo-relative 目录；可加载 SQLite metadata 边界
  可暴露重复分隔符/点段/反斜杠等非 canonical 目录 key，原样接受，不增加
  builder-only metadata 限制）；`truncated=true` 必非空。`work` 闭集
  `{algorithm,binary_search_probes,sequential_paths_checked,paths_accessed,
  entries_returned}`，`algorithm` 固定
  `sorted_directory_paths_prefix_binary_search`，四个计数为当前 64-bit Rust
  usize 非负整数（schema 范围 0..=18446744073709551615）。独立 helper
  `check_tree_descendants_data_semantics` 无 oracle 时可证明：canonical
  directory、entries 非空且唯一、严格 UTF-8 字节升序、每项位于查询目录
  segment-boundary 前缀下（拒绝自身与 `a/bc` 类跨段/兄弟前缀）、
  `len(entries)<=limit`、`paths_accessed==binary_search_probes+
  sequential_paths_checked`、`entries_returned==len(entries)`、
  `sequential_paths_checked<=limit+1`、`truncated=true` 时
  `len(entries)==limit` 且 `sequential_paths_checked==limit+1`。此外无 oracle
  也强制局部计数不变量：每条返回路径必被顺查一次、至多再多一次不匹配边界
  检查，故 `len(entries)<=sequential_paths_checked<=len(entries)+1`；任何正
  顺扫必先对非空列表做二分探测，故 `sequential_paths_checked>0 =>
  binary_search_probes>0`；完整（`truncated=false`）root 查询的空前缀匹配
  全部非 root 目录，无额外不匹配边界，故 `sequential_paths_checked==
  len(entries)` 且 `binary_search_probes==len(entries).bit_length()`（空列表
  为 0；truncated root 也要求 `probes>=bit_length(limit+1)`）。因此
  `seq=0/1`、`seq>len+1`、正整数顺扫却 `probes=0`、complete root 多一次边界
  等不可能协调篡改均无需 oracle 即被拒绝。schema 与无 oracle helper
  **不能**证明返回集合/截断相对固定快照的真实成员关系，或那些仍满足局部
  不变量的精确探测/顺扫值；`requested_limit`（缺省 20/严格 1..=100 不 clamp，
  前导零字符串接受）、`requested_directory`（独立 clean_rel_path 镜像含 raw
  字节/NUL/逃根校验）、`expected_snapshot_id`、`expected_entry_count`、
  `expected_entries`、`expected_truncated` 绑定查询上下文和 oracle 预期；
  只有传入完整固定目录 key 集合 `directory_oracle` 时，helper 才通过独立
  UTF-8 字节排序、精确下界二分与顺扫复算证明精确 entries 顺序/截断/每个
  work 计数。空/不存在/末尾查询可合法拥有不同顺扫计数（leaf/nonmatching
  seq=1、超尾 missing seq=0 且 probes>0、恰好 K 的 0/1 边界均保留）；满足
  局部不变量的 coordinated work 篡改（如非 root 页面同时调整 probes 与
  seq 保持和与界）只能由真实目录 oracle 识别；work 绝非目录总量、预处理或
  全量扫描。
- **真实测试**：`TreeDescendantsContractHttpSchemaTest` 新增真实 Git A/B
  两代（`--snapshot A` 固定 A 而 CURRENT B + 默认 B；dirty/live/未跟踪
  不入索引；CURRENT 临时 tombstone 仍可读）与独立 `git ls-tree -r --name-only
  -z` 父目录展开（排除文件/自身）、UTF-8 字节排序、K/K+1 oracle 逐字段对拍
  全部响应字段；覆盖 root/leaf/缺失/文件路径、`a/b` 与 `a/bc`/`a/b2`/`a/b!x`
  兄弟前缀、deep、真实 20/100/101 目录宽分支（K=1/20/100、恰好 K/超过 K、
  20 与 100 非匹配边界 checked）、Unicode NFC/NFD/中文/空格、字面 `+`/
  `%2F` 和相邻路径 raw URL 一次解码（双编码负控）、4096/4097 UTF8 字节
  （含 4096 字节 alias 规范化为 `a/b` 与 4096/4097 多字节）、全部 alias、
  前导零 limit、pin 原始优先/no trim、extraction/whitelist 400 先于 pin、
  disable 409/HEAD 405/旧 tree/capabilities 开关与 limits、非 loopback 启动
  拒绝、真实 payload schema/helper 正负控（缺/多/类型/边界、非 canonical
  directory helper-only、顺序/重复/自身/跨段、邻目录替换与 coordinated
  work 篡改仅 oracle 可识别、虚构 limit/truncated/query context、opaque/CRLF/
  usize max 正控）；loadable metadata fixture 经 SQLite `files.path/path_key`
  写入重复分隔符/反斜杠/`.`/`..`/`%2F`/CRLF 目录 key，验证 schema/helper
  原样接受、查询 canonical directory 不回写 metadata、oracle/work 精确；
  所有测试校验 CURRENT/index 主文件/repo 指纹不变。新增 OpenAPI 合同测试
  验证第 20 路径、参数/响应/409 code enum/schema `$ref`/info #215 描述；
  既有 #120 库、#123 server/CLI 测试保持。复现：
  `python tools/test_api_v1_schema.py TreeDescendantsContractHttpSchemaTest`。

## 8.13 Web 显式递归子目录 Top-K 入口（#124）

**范围（Web-only）**：在已加载目录视图的 `.dir-actions` 区域（紧随 #94
`Directory history` 入口）增加显式 `Find descendant directories` 按钮
`.tree-descendant-open`，只有
`capabilities.features.tree_descendant_top_k === true` 时可用；复用 #123
`GET /api/v1/tree/descendants`，不新增后端/路由/schema/CLI 或查询语义，不改旧
`/api/v1/tree` `depth=1`/直接子项分页/目录历史，#122 全限定符号输入/候选/模式
保持不变。不会自动请求、自动建议或增加续页/文件搜索。Capabilities 在既有
`loadDirectoryPaginationCapability()` 流程中读取 `tree_descendant_top_k`，默认
`false`，capabilities 失败/重试/未知状态时重置 `false`。

**显式动作与能力门禁**：

- 已加载目录（含根目录 `dir=`/`/`；缺省 `directory` 等同根）都会渲染动作：
  capability 为 `true` 时渲染并可用 `.tree-descendant-open`（带
  `title`/`aria-label`，不自动聚焦、不自动触发、不写 URL/历史）；capability
  缺失或 `false` 时渲染 `.tree-descendant-unavailable`（`role=status`，说明
  `features.tree_descendant_top_k` 未提供且 no fallback），不发任何
  `/api/v1/tree/descendants` 请求，也不显示 `.tree-descendant-empty` 或伪装成
  “无后代目录”。
- 目录身份与 #94 相同：`directoryHistoryPath(path)` 仅去掉首尾 `/`（根为
  `''`，`/`、`//src//` 等斜杠别名归一，保留空格/中文/字面 `%+`）；地址栏原始
  `dir` 拼写不改。点击动作时才捕获当前固定 `snapshotId` 与目录，请求恰为
  `GET /api/v1/tree/descendants?snapshot_id=<pin>&directory=<canonical>`（两个
  参数均 `encodeURIComponent` 一次；根目录发送 `directory=`），不发送
  `limit`（使用 #123 默认 20）、cursor/offset/depth/path 等参数。请求使用
  `api(..., { requireSnapshot: false })`（pin 已显式在 URL/响应校验中），响应
  必须满足 `snapshot_id` 等于捕获 pin、`directory` 等于请求规范目录、
  `entries[]` 每项为非空字符串 `path`、`limit` 为有限数字、`truncated` 为
  boolean；pin 不符按 `SnapshotError(409, 'snapshot_mismatch')` 呈现，绝不回落
  CURRENT；服务端 typed 409（`api()` 统一映射为 `SnapshotError`）以及 404/500
  均显式错误。

**面板与交互**：

- 面板插入右侧 `#xref` 区域（`.tree-descendant-panel`，`role=region`），目录
  列表仍留在 results 区域，错误绝不清空目录行。标题/元信息显示固定 pin、规范
  directory 与 Top-K limit；loading 文案 `.tree-descendant-loading`；成功按 API
  原序用 `.tree-descendant-list` > button `.tree-descendant-entry`（`textContent`
  普通文本、`data-path`/`data-snapshot-id`/`aria-label`）展示 canonical path，
  不本地重排/合并/截断。
- `truncated=true` 显示 `.tree-descendant-truncated`（`role=status`，仅说明已知
  还有更多、展示前 `limit` 条，不推断总数、不提供 Load more/分页/自动续页）；
  `entries.length===0 && !truncated` 才显示 `.tree-descendant-empty`；K 恰好
  等于匹配数时 `truncated=false` 且无截断提示。
- 错误面板 `.tree-descendant-error`（`role=alert`，`data-error-code`/
  `data-http-status`）区分 409 `snapshot_mismatch`
  （`.tree-descendant-snapshot-mismatch`，明确 “No fallback to the current
  snapshot was performed” 与请求 pin）、typed/HTTP 错误（含 `tree_descendant_unavailable`）
  与响应校验失败；失败后显示显式 `.tree-descendant-retry`，重试使用同一固定
  pin 与目录发起全新请求，不缓存旧失败、不自动重试/回落。
- 点击 `.tree-descendant-entry` 前校验当前 token/epoch/detail/pin/目录/面板仍在
  文档且未进入文件视图，通过后调用既有 `showDirectory(item.path, true)` 打开该
  pin 的规范目录（push history、更新 URL `dir`）；点击不会改写 URL/历史栈。
  `.tree-descendant-close` 在当前 token 匹配时丢弃任何 in-flight 结果、清空
  xref 并在入口仍连接时回焦 `.tree-descendant-open`；重复显式点击动作递增
  `treeDescendantToken` 并替换为新面板。独立 `treeDescendantToken` +
  `treeDescendantPanel` 捕获 `viewEpoch`/`detailEpoch`/directory/snapshot 与
  `currentPath === null`/`panel.isConnected`：切目录、打开文件、Back/Forward、
  关闭或 pin 变化后迟到成功/错误一律丢弃，不复活旧面板、不产生死按钮；
  `clearXref()`/`applyUrlState()` 主动失效面板；面板开关不改变
  `viewEpoch`/`searchRequestSeq`/`detailEpoch` 既有语义。
- **与 #101 目录历史面板的右侧面板互斥**：打开 descendant 面板会同时使
  `directoryHistoryPanel`/`activeDirectoryHistoryPageSession` 及 token 失效
  （并清理其 `inFlight`/`restarting`），打开目录历史会反向失效 descendant
  token/panel；被丢弃的目录历史首屏、Load more 或 Reload/Restart 响应在早退时
  显式清理 inFlight/restarting，面板替换后再次显式点击 Directory history 会
  发起全新首屏请求且可用，不因旧响应永久卡住防重；已打开且仍连接的当前面板
  加载中防重与 idle 复用（#101）语义保持不变，旧请求不复活。

**Web 测试与复现**：

- `web/tests/xref-nav.spec.ts` 新增 8 项 hermetic（当前全量 `npm run test:ui`
  **257 passed**）：capability 关闭/缺失零请求、
  根目录/浏览/焦点/切目录后仍无请求且明确 `.tree-descendant-unavailable`；
  capability 开启后的根/深层/空结果/精确 K 与 K+1、Unicode/空格/字面 `+%_`、
  请求参数恰为 `snapshot_id`+`directory`、不写 URL/历史、重复显式请求与点击
  打开固定 pin 目录；错 pin 响应（409 无回落）、HTTP 500、重试同 pin；
  pending 时切目录/Close 回焦/重新打开不复活；pending 时 Back/Forward 不复活
  且动作仍可用；与 #101 目录历史右侧面板双向互换（pending 首屏双向、pending
  Load more、pending Reload/Restart 被 descendant 替换后旧响应不复活/清理
  inFlight/restarting、再次显式 Directory history 有全新请求且可用，同时保留
  已连接当前面板的加载中防重与 idle 复用）。
- `web/tests/tree-descendant-real.e2e.ts` 3 项真实 Git A/B + 实际 TCP
  `xref serve --tree-descendants`（及默认关闭 server）+ Chromium：独立
  `git ls-tree -r --name-only -z <commit>` 祖先目录 oracle 逐项对拍根/深层/
  同前缀兄弟/空结果/精确 K=20 与 K+1/Unicode/空格/字面 `+%_`，两代
  rename/move/add/delete/dirty（`git mv` 目录改名、移动/删除/新增目录、未跟踪
  dirty 不混入）；点击后代目录身份经 URL `dir` 与同 pin `/api/v1/tree` 校验；
  默认关闭 server capabilities `tree_descendant_top_k=false`、零 UI 请求、typed
  409 与明确 unavailable；真实 TCP 错 pin 409 + UI 409 错 pin 反馈 + 200 错
  snapshot 响应反馈（明确 no fallback）+ 旧 pin URL 零请求且不回落 CURRENT；
  500 重试、pending 切目录/Close/Back/Forward 不复活且无死按钮。
- 构建与回归：`cd web && npm run test:build-base` 校验 `/`、`/openxref/` 与
  嵌套 `/openxref/xnu/` 三种部署 base 构建；`npm run test:ui` 全量 hermetic
  回归（含旧 depth=1 目录分页/目录历史/#122 交互）；真实 e2e 在
  `playwright.real.config.ts` 中，`npm run build` 后以
  `XREF_BIN=../target/debug/xref.exe npx playwright test -c playwright.real.config.ts tree-descendant-real.e2e.ts`
  复现。

## 8.14 `GET /api/v1/file/find`（#156 固定快照整文件单行字面查找 HTTP 适配）

独立只读路由（始终注册，无额外 opt-in flag），薄转发一次 #154
`Searcher::file_literal_find`，不实现 UI/MCP/cursor/全量计数、不修改库/索引/
schema/`INDEX_FORMAT`/生产 capture，也不改旧 `/api/v1/file`、`/api/v1/search`
行为。

- **严格四参数与单次 decode**：仅接受 `snapshot_id`、`path`、`needle` 与可选
  `limit`；未知 key、重复参数（decoded 后同名）、malformed percent、非法
  UTF-8 及类型错误均为 typed `400 bad_request`。查询 key/value 由既有共享
  extractor 按 form/percent 规则只解码一次且校验不写回，因此不存在第二次
  decode：raw `+` 解码为空格（字面 `+` 须由调用方编码为 `%2B`，字面 `%`
  为 `%25`）；二次编码路径被解码一次后是另一个字面路径（不会二次解码到
  真实文件）。
- **参数语义与错 pin 优先**：`snapshot_id` 必填非空；错 pin（任何非空不匹配
  值）在 `limit`/`path`/`needle` 校验前 typed `409 snapshot_mismatch`（即错
  pin + 缺 path/非法 limit 仍 409），不回退 CURRENT/worktree/HEAD/其它代。
  `path` 为原始一次 decode 后的精确 literal normalized index-relative 路径
  （非空、`<=4096` UTF-8 bytes、`/` 分隔、无 NUL/control/`\`/`:`、非绝对、
  无 `.`/`..`/空组件；Unicode、空格、字面 `%`/`+`、NFC/NFD 是普通字符；不
  trim、不大小写折叠、不 Unicode 归一化、不拆 `::`/`.`、不当 glob/regex）。
  `needle` 为非空单行 UTF-8 literal `<=4096` bytes、无 NUL/CR/LF、大小写敏感。
  `limit` 为严格十进制整数 `1..=200`、默认 20、不 clamp（空、`+1`、负数、
  小数、非数字、`0`、`>=201` 均 `400 bad_request`）。合法结构仅调用一次
  #154 查询并保留既有 shared admission/worker 约束；固定 8 MiB 逻辑源字节
  预算不可由任何请求参数提高（`budget`/`cursor` 等未知参数直接 400）。
- **成功响应（JSON 精确字段）**：`{"snapshot_id","path","needle","limit",
  "entries":[{"line","character","end_line","end_character","byte_start",
  "byte_end"}],"outcome","work"}`，无 `total`/`cursor`/`next_cursor`/
  snippet/额外字段。`entries` 保持 #154 同文件排序（`byte_start` 升序、
  同列/重叠匹配全部保留）；`line`/`character`/`end_line`/`end_character` 为
  0-based half-open UTF-16 坐标（沿用仅 `\n` 换行、CRLF 的 `\r` 留在前一行、
  裸 `\r` 是普通字符的既有 EOL 契约），`byte_start`/`byte_end` 为 0-based
  half-open 原始 UTF-8 byte offset；单行 needle 保证 `end_line==line`。三态
  不压平：`complete`（扫描到 EOF 且至多 K 个命中；空 entries 为已证无匹配）、
  `truncated`（观察到第 K+1 个命中，entries 为前 K 个，不返回总数）、
  `budget_exhausted`（8 MiB 逻辑源字节预算内未到 EOF/未证 K+1；其空 entries
  是部分/未知，绝非 no-match/404）。`work` 全字段直接映射自 #154，不重算/
  不重复全文件读取/不重排：`algorithm`、`scan_budget_bytes`（恒 8388608）、
  `bytes_read`、`bytes_scanned`、`files_read`（恒 1）、`files_scanned`（恒 1）、
  `matches_seen`（含 K+1 lookahead）、`entries_returned`。口径澄清：
  `bytes_read` 是已验证为完整 UTF-8 的源内容前缀的逻辑字节长度（预算切在
  多字节字符中间时回退到最后一个完整字符），**不是** OS 物理 I/O 或 CPU
  重复访问数；`bytes_scanned` 是匹配器实际走过的字节前缀（至多
  `bytes_read`）。
- **错误语义（脱敏且区别于 no-hit）**：`InvalidPath`/`InvalidNeedle`/
  `InvalidLimit` → `400 bad_request`；文件不存在或捕获时被跳过（`max_file_size`/
  前 8 KiB NUL/非 UTF-8）→ `404 not_found`；错 pin → `409 snapshot_mismatch`；
  `BinaryContent`（前 8 KiB NUL）/`UnsupportedEncoding`（非合法 UTF-8，含预算
  前缀非法）/`ContentMissing`（pack range 不可用）→ 固定 `409
  file_content_unavailable`，按原因给固定脱敏消息（不含源文本、SQL、内部
  错误或本机/索引路径），绝不作为 200 空结果；`Storage` → 脱敏 `500
  internal`。错误 envelope 仍为 shared `{error,code,retryable:false}`，不带
  `entries`/`outcome`/`work`。`HEAD /api/v1/file/find` 显式 `405` +
  `Allow: GET` + 空 body（含 malformed query 亦零解析/读取副作用）；其他
  method 返回 405 且无写入。
- **Capabilities**：`endpoints` 包含 `/api/v1/file/find`；
  `features.file_literal_find=true`；`limits` 增加 `file_find_limit_default=20`、
  `file_find_limit_max=200`、`file_find_needle_max_bytes=4096`、
  `file_find_path_max_bytes=4096`、`file_find_scan_budget_bytes=8388608`；顶层
  `file_literal_find` 对象含 `enabled`、`endpoint`、相同限额、
  `outcomes=["complete","truncated","budget_exhausted"]`、`bytes_read_note`
  与 `limitation`（见 §2.4）。
- **共享 schema/contract**：`docs/api/schemas/file-find-response.schema.json`
  为 closed schema；`docs/api/schemas/error.schema.json` 增加
  `file_content_unavailable`；`docs/api/openapi-v1.yaml` 增加该路径 200/400/
  404/409/500/503 与严格参数；`docs/api/schema-contract.md` 更新覆盖清单；
  `tools/test_api_v1_schema.py` 对真实 `xref serve` 响应/错误与 synthetic
  `budget_exhausted` 执行 Draft202012 校验。
- **真实测试**：
  - `crates/xref-server/tests/file_find.rs` 2 passed：in-process router 与
    #154 库逐字段对拍（long >5000 行、重叠、CRLF/裸 CR、emoji/CJK、NFC/NFD、
    字面 `%+`/空格、4096 needle 边界、K/K+1/limit 200、no-hit/空文件、缺失与
    capture-skipped 404）、严格 query 负控（未知/重复/malformed/UTF-8/limit
    边界/pin 优先 409）、注入 pack 二进制/非法 UTF-8 的固定 409
    `file_content_unavailable` 脱敏、HEAD 405+`Allow: GET`、POST/PUT/DELETE/
    PATCH 405、capabilities、旧 `/file` 与 `/search` 回归、无 CURRENT/generation
    副作用；另一项 8 MiB 边界/超限测试覆盖 8 MiB 精确文件 tail `complete`、
    >8 MiB 截断多字节字符前缀 `budget_exhausted`（空 entries 与 prefix partial
    均非 complete）、预算外 tail 不可见、预算内 K+1 `truncated` 与拒绝
    `budget` 提额参数。
  - `crates/xref-cli/tests/file_find_serve.rs` 1 passed：真实 Git A/B 两代 +
    两份固定 `--snapshot` 真实 TCP `xref serve`，对同 pin #154 库 oracle 与
    独立 `git show` blob byte/UTF-16 oracle 逐项对拍（>5000 行两端、重叠、
    CRLF/emoji、裸 CR、字面 `%+`/空格/NFC/NFD path/query、4096/4097 负控、
    8 MiB 边界与 >8 MiB 空 partial/字符跨界/K+1、未捕获/不存在 404、错 pin
    优先 409、raw URL 重复/未知/malformed/非法 UTF-8 400、HEAD/其他 method、
    注入 pack 内容不可用脱敏 409、A/B 隔离与 dirty 工作树不可见、B 增加 64
    个无关文件时共享文件 entries/work 不变、capabilities、旧 `/file`/`/search`
    回归、无 CURRENT/generation 副作用）。
  - `cargo test -p xref-server --lib file_literal_error_mapping_splits_typed_errors_and_sanitizes_content_storage`
    1 passed：四种错误类映射 400/404/409/500、`file_content_unavailable` 与
    `internal` 脱敏消息断言（不含源/SQL/本机路径/token）。

## 8.15 `GET /api/v1/search/literal`（#315 固定快照单字面全文可恢复分页 HTTP 适配）

独立显式 opt-in、只读路由，仅挂在 normal loaded-snapshot main router；薄转发
一次已验收的 #314 `Searcher::search_literal_fulltext_page_with_checkpoint`，
不实现匹配器，不接受调用方预算，不修改旧 `/api/v1/search`（offset/500/10000
cap 与 8 字段响应）、`/api/v1/search/ast`、retained router、CLI/MCP/context/
旧 Web 模式、mount selector、query 语法或 `INDEX_FORMAT=22`；后续 #317 仅新增
显式 Web 薄消费模式（见下方 Web bullet）。详见
`docs/search-literal-http.md`、`docs/literal-fulltext-resumable.md` 与
`docs/web-literal-paged-search.md`。

- **方法与 HEAD**：`GET` 为唯一允许方法；专用 `HEAD` handler 恒返回 `405` +
  `Allow: GET` + 空 body，不做 query 提取/pin/limit/query/cursor 校验、
  admission、搜索或存储工作（malformed/未知 query 亦零工作）；其它非 GET 方法
  405。请求仍经共享 `run()` admission/lease/worker 与固定执行期限，无 session/
  cache。
- **严格请求白名单与一次 decode**：仅接受 `snapshot_id`、`q`，可选 `limit`、
  `cursor`。未知参数（`offset`、`mount`、`scope_evidence`、`kind`、`literal`、
  `page_size`、`budget`/`max_content_read_bytes` 等预算或别名）、once decode
  后重复 key（含 `%71` 等价 `q`）、malformed/truncated percent、非法 UTF-8
  key/value 均于 admission 前 typed `400 bad_request`。值只按 form/percent
  解码一次且校验不写回：raw `+` 为空格（字面 `+` 用 `%2B`，字面 `%` 用
  `%25`，`%2520` 一次解码后是字面 `%20`）；Unicode 按字节保留，NFC 与 NFD 是
  不同字面（不归一化）。
- **参数语义**：`snapshot_id` 必填非空 exact loaded pin（缺失/空 400；任意非空
  不匹配含 padded/`CURRENT`/旧代 pin 为 409 `snapshot_mismatch`，不 trim、不
  自动选 CURRENT/不回退）；`q` 按 legacy `parse_query` 只接受单个非空
  `Pattern::Substring` 或 `Pattern::Phrase`（UTF-8 `<=4096` bytes），保留默认
  case-insensitive 与 `case:yes/true/sensitive/on`，regex/多 pattern/`file:`/
  `lang:`/`sym:`/`-path:` 过滤/空 query/空 phrase/超长均 `400 bad_request`；
  `limit` 严格 ASCII 十进制 `1..=200` 默认 100，绝不 clamp；`cursor` 为 bounded
  `lsf1` token（`<=4096` bytes），只作 continuation binding，不是授权凭据。
- **校验优先级**：raw 语法/一次 decode 400 → `snapshot_id` 显式非空 400 →
  pin 相等 409 → `limit` 400 → query shape/literal 400 → cursor 完整性/版本/
  绑定/位置（400 `invalid_cursor`/`unsupported_cursor_version`/
  `non_advancing_cursor`；409 `snapshot_mismatch`/`cursor_query_mismatch`/
  `cursor_case_mismatch`）→ 共享 execution deadline `504
  search_deadline_exceeded`。typed 校验错误优先于 deadline。
- **固定预算与服务端限制**：固定 `DEFAULT_LITERAL_SEARCH_BUDGET`（候选 metadata
  100,000 files/64 MiB、内容读取 512 MiB、regex 计算 512 MiB、匹配生成
  1,000,000、位置转换 200、line table 512 MiB），请求参数不能放宽；页硬上限
  `limit<=200`；序列化成功响应硬上限 2,097,152 bytes（超限 `413
  response_too_large`，不返回 partial 200）。deadline gate 覆盖 planner 前/后、
  扫描/匹配/位置边界、最终页提交、adapter 渲染前与 serialization 后；任何
  error/cancel/deadline 均不交付 partial 200。
- **成功响应闭集（14 字段）**：`snapshot_id,literal,pattern_kind,case_sensitive,
  limit,continuation,global_no_match,hits,outcome,next_cursor,continuable,
  budget_exhausted_reason,coordinates,work`，无 `total`。`hits` 直接复用 #314
  legacy `SearchHit` 字段（不重读源、不重算坐标）：`path,kind("match"),text,
  start_byte,end_byte,line,col,highlight_start,highlight_end`，按 path UTF-8
  字节序及半开 byte range 排序且同文件不重叠。`coordinates` 明确单位：
  `start_byte/end_byte` 为 0-based half-open 原始 UTF-8 字节偏移；`line` 为
  1-based display 行；`col` 为 1-based **UTF-8 字节列**（不虚称 UTF-16）；
  `highlight_start/highlight_end` 为相对 snippet `text` 的 0-based half-open
  UTF-16 code units（不可见为 null）。`continuation` 表示请求带 cursor；
  `continuable == next_cursor!=null`。`outcome` 三态：`exhausted`（该页恢复
  范围到达末尾，cursor null）、`has_more`（恰 `limit` 条 + 第 `limit+1`
  lookahead 命中，cursor 非空）、`budget_exhausted`（固定预算停止，不冒充
  exhausted；`budget_exhausted_reason == work.budget_exhausted_kind`）。
  **仅 `continuation=false && outcome=exhausted && hits=[]` 时
  `global_no_match=true`**（完整首屏已证无匹配）；空 continuation `exhausted`
  尾页 `global_no_match=false`（仅证明恢复点之后无剩余，不宣称全查询无匹配）；
  零命中 `budget_exhausted` 恒 false 且 `next_cursor=null`/`continuable=false`，
  为终止态：此 token 无法继续且服务端预算固定，客户端不得循环重试同一 cursor；
  有命中的 budget partial 才带 cursor 并严格前进。`work` 完整回显 #314 23 字段
  per-page 语义计数：planner 每页重建（`candidate_planner_runs=1`）、line table
  重建与内容读取如实计量、`entries_returned=position_conversions=hits.len()`、
  `recomputed_previous_page_hits=0`，不重算前页已返回命中。
- **错误 envelope**：沿用闭集 `error.schema.json`（除 503 `busy` 外
  `retryable=false`）：400 `bad_request/invalid_cursor/unsupported_cursor_version/
  non_advancing_cursor`；409 `snapshot_mismatch/cursor_query_mismatch/
  cursor_case_mismatch`；413 `response_too_large`；500 脱敏 `internal`；
  503 `busy`；504 `search_deadline_exceeded`。消息不含 SQL/源/本机路径/库原文。
- **#316 MCP 薄适配**：`xref mcp` 新增第 28 个只读工具
  `openxref_search_literal`，仅薄映射本路由；工具总数 27→28，旧 27 工具输入/
  响应/相对顺序、HTTP/能力/索引/普通 CLI/Web/context/retained/mount 均不变。
  闭集 schema 为 required raw 非空 `snapshot_id`、raw string `q`、可选
  omitted-only strict integer `limit` 1..=200（default 100，省略不传由 HTTP
  默认决定，不 clamp）、可选 omitted-only raw string `cursor`；结构/类型/
  unknown/extra（null/bool/float/offset/mount/budget/URL 等）本地 typed 400
  零 GET，合法 string q/cursor（含空/regex/多 pattern/filter/超长/malformed/
  unsupported-version/wrong-pin/query/kind/case/tampered/非前进/超长 cursor）
  原样一次编码转发，由 HTTP typed reject；本地顺序 closed schema → required
  pin → limit → cursor 类型（including wrong pin + invalid limit 零 GET），
  结构合法时保留 HTTP pin 优先级；显式 pin 不自动选 CURRENT；每次可接受调用
  恰一次 GET，无 preflight/retry/自动续页/fallback/第二 GET。200 闭集 14 字段
  response 直接作为 `structuredContent`/`response`（无 wrapper，text JSON
  相等），仅在 200 后 fail-closed 校验 pin（200 wrong pin → typed 409
  `snapshot_mismatch` + re-pin hint）、effective limit、cursor 存在绑定
  `continuation`、共享 legacy `parse_query` 绑定 literal/kind/case（不另造
  evaluator、不提前取代 backend typed errors）、closed 9-field hits 的 UTF-8
  path 顺序/非重叠 byte range/坐标边界/UTF-16 snippet highlight、fixed
  coordinates、outcome/next_cursor/continuable/global_no_match/budget_reason/
  closed 23-field work 及固定 #314 预算 counters；不据 opaque cursor 宣称
  授权/匹配/全局完整性，空 continuation exhausted 不冒充全局 no-match，
  零命中 budget_exhausted terminal 不循环重试，partial budget 保留 cursor；
  旧 server 404/legacy 200 shape 不降级成功；backend typed 400/409/413/503/
  504 原样透传 `_meta.http_status`/retryability。annotations 为
  readOnlyHint=true/destructiveHint=false/idempotentHint=true/openWorldHint=
  false。真实匿名 Git A/B + local TCP + stdio（>1200 单文件、>10000 全局逐页
  raw HTTP/raw Git oracle、Unicode/CRLF/NFC/NFD/+%、cursor 续页/重放/错绑定、
  dirty/A/B 隔离、空首屏/空尾、local 400 零 GET、typed pass-through、old 200
  shape、synthetic budget partial/zero-hit、response binding negative matrix）
  在 `crates/xref-cli/tests/mcp_search_literal_serve.rs`；官方 SDK 1.27.0
  `tools/verify_mcp_sdk_interop.py` 扩展发现/schema/真实调用/直连 HTTP 对拍/
  续页/错 pin（28 tools、128 checks、A=154/B=145 proxy requests），
  `tools/test_verify_mcp_sdk_interop.py` 同步；real-project report verifier
  保留 #301..#315 27-tool 历史档位并只对当前 28-tool clean binary 接受新集合。
- **#317 Web 显式 `Literal (paged)` 薄消费（Web-only）**：新增独立模式
  `literal-paged`（deep link 也识别 `mode=literal`，不回落 Full），仅在
  `features.literal_fulltext_cursor=true` + endpoints 含本路由 + 顶层闭集
  detail 精确匹配时启用；旧/未知/错误能力显式 `.literal-paged-unavailable`
  零本路由/旧 search GET，无 fallback。首屏一次 GET（`snapshot_id,q,limit`
  1..200），仅手动 Next page 原样带服务端 opaque `next_cursor` 一次，无自动
  续页/重试/换 pin/offset 回退，cursor 不进入 URL/history/DOM；selected/
  pending/unresolved Full mount 意图零 GET 并须显式清除/取消。纯
  `web/src/literalPagedSearch.ts` 对 200 做闭集 14/9/8/23 字段、pin/limit/
  continuation、cursor 形状/前进/输入回显/循环、顺序/范围/UTF-16 highlight、
  固定 coordinates、global_no_match/空续页/budget partial/zero-hit、work/
  budget 校验；有界页替换只保留当前页（`not a total`），q/limit/模式/pin/
  scope 变化立即失效旧 session 与 stale 响应；行只打开固定 pin + 1-based
  line，UTF-8 byte col 不混作 UTF-16 char。HTTP/库/CLI/MCP/context/retained/
  mount/AST/其他 grammar 均不改；详见 `docs/web-literal-paged-search.md`。
  Literal URL/历史恢复带 `mount`（合法/未知/空值）在发任何 search GET 前建立
  pending/unresolved Full scope 并显示 mount block，切回 Full 恢复未清除 scope
  （已验证/pending 恢复 scoped Full，unresolved/空值转 Full 提示）；显式 Clear
  后才单次首屏。URL/历史恢复缺/空 `snapshot_id` 显示显式 pin prompt 零请求，
  Enter/刷新/Back/Forward 不可自动绑定 loaded/CURRENT，用户显式点击 loaded
  snapshot 动作后才写 exact pin 并发一次首屏；旧 pin 仍 pinned-unavailable 零
  literal GET；正常欢迎页手动新建 Literal 搜索不受影响。
  测试：`web/tests/web-literal-paged.spec.ts`（19 tests）与真实匿名 Git A/B +
  actual TCP + Chromium raw blob oracle 的
  `web/tests/web-literal-paged-real.e2e.ts`（5 tests：1,250 单文件 7 页、
  12,258 全局 62 页、Unicode/CRLF/+%/NFC/NFD/phrase/dirty/A-B pin/刷新导航、
  mount unresolved 零 GET、capability-off unavailable、真实多 mount Literal
  URL 恢复与显式 pin prompt）。
- **Capabilities/schema 契约**：默认 capabilities 变为 **37 endpoints / 35
  features / 76 limits**（3 条独立可选 mount 路由全注册时最多 40/38/76）；
  `endpoints` 增加 `/api/v1/search/literal`、固定 feature
  `literal_fulltext_cursor=true`、新增顶层闭集 detail
  `literal_fulltext_cursor`（`enabled`、`endpoint`、
  `http_only_opt_in=true`、`retained_router_supported=false`、limit/cursor/
  literal/response 上限、固定 budget 七项、`budgets_caller_adjustable=false`、
  outcomes、cursor_binding、limitation）；不新增顶层 `limits` key（保持 76）。
  `docs/api/schemas/search-literal-response.schema.json` 为闭集响应 schema；
  `error.schema.json` 增加 `cursor_case_mismatch` 与 `non_advancing_cursor`；
  `openapi-v1.yaml` 增加 GET/HEAD path、参数、响应与错误码；
  `tools/test_api_v1_schema.py` 增加独立 `check_search_literal_data_semantics`
  （闭集/UTF-8 literal 字节/严格整数/命中排序非重叠/坐标/outcome-cursor-
  global_no_match-budget-work 耦合/固定预算与 cursor 绑定前进），
  `SearchLiteralSchemaContractTest` 正反 schema/OpenAPI/语义测试与
  `SearchLiteralHttpSchemaTest` 真实 `xref serve` TCP 校验。
- **真实测试与脱敏证据**：`crates/xref-server/tests/search_literal.rs` 2 passed
  （匿名临时真实 Git A/B，commit A `d7b7538e884b8e0c9803c0e1ab990e55d0416701`、
  B `c2411d964838ea0727c860255257316a6608b47a`）：单文件 1,250 行
  `dense_needle`（`needle` 2,500）、全局 `needle` >10,000、稀疏/空/跨文件边界
  10+10、Kelvin/长 s/emoji/CJK/CRLF/NFC vs NFD/跨行 phrase/重叠 `aaaa`/长行
  snippet/字面 `+%` 空格、B 后 dirty 不泄漏；真实 loopback TCP 对独立 raw
  `git show` regex/byte oracle 与库层逐页全字段对拍，limit 1/7/200、默认
  limit 100；raw 未知/预算/重复/malformed/UTF-8 400、缺/空 pin 优先、错/
  padded/CURRENT pin 409、cursor 错 pin/query/kind/case/version/checksum/
  oversized/非前进/越界/非 UTF-8 边界 typed reject、空首屏 vs 空 continuation
  尾页、固定期限 504 与 pin/query/cursor 优先级、旧 `/search` 500/10000 cap
  与旧 `/search/ast` 闭集、capabilities 与无 CURRENT/索引写副作用；另
  `crates/xref-server/src/lib.rs` 单测覆盖 zero-hit budget 终止映射、2 MiB
  响应上限 413、adapter 渲染前与 serialization 后 deadline gate。
  `docs/search-literal-http.md` 记录一次 debug 构建公开脱敏 work 证据
  （`dense_needle` limit 7 共 179 页；page 1/10/100 的 planner、
  content_read_bytes=37500、line_table_bytes=37500、regex_evaluated_bytes=
  37500/35611/16711、matches_generated=8、position_conversions=7、
  entries_returned=7、recomputed_previous_page_hits=0），不含本机路径/账户/
  机器配置，不声称 Android17 性能或 retained/CLI/MCP/context/Web 支持。
  复现：`cargo test --locked -p xref-server --test search_literal`、
  `cargo test --locked -p xref-server --lib literal_search_`、
  `python -m unittest tools.test_api_v1_schema.SearchLiteralSchemaContractTest -v`。

## 8.16 `GET /api/v1/symbols/name-prefix/pages`（#319 固定快照符号名前缀可恢复续页 HTTP 适配）

独立 opt-in、只读路由，仅挂在 normal loaded-snapshot main router；薄适配已验收
#318 `Searcher::symbol_name_prefix_page`。不修改旧 `/api/v1/symbols/name-prefix`
Top-K（#102/#103/#228 五字段响应/schema/caps 逐字保留）、旧 `/api/v1/symbols`
offset、`/api/v1/symbols/name-substring`、`/api/v1/symbols/name-qualified`、
retained adapters、CLI/MCP/context/Web 或 `INDEX_FORMAT=22`。详见
`docs/symbol-name-prefix-pages-http.md` 与 #318 `docs/symbol-name-prefix-pages.md`。

- **方法与 HEAD**：GET 唯一允许方法；专用 HEAD 恒 `405` + `Allow: GET` + 空 body，
  零 query 提取/pin/limit/prefix/cursor 校验/admission/数据库工作（malformed/
  未知 query 亦零工作）；其他非 GET 方法 `405` 空 body。仍走共享 `run()`。
- **严格请求白名单**：仅 `snapshot_id,prefix,limit,cursor`，key/value 各
  percent/form 解码一次；未知（含 `offset`/`mount`/`page_size`/`budget`）、
  once decode 后重复 key（含编码变体）、malformed/truncated percent、非法
  UTF-8 均 admission 前 typed `400 bad_request`。缺失/空 pin `400 bad_request`；
  任意非空错 pin（含 padded/空白/`CURRENT`/旧代）`409 snapshot_mismatch` 于
  limit/prefix/cursor 之前，不 trim/不重开/不切 CURRENT/不重试。`limit` 严格
  ASCII 十进制 `1..=100` 默认 20，never clamped（合法前导零按数值）；`prefix`
  必填字面 UTF-8 字节前缀，空/NUL/>4096 bytes typed 400，无 trim/大小写折叠/
  NFC-NFD 归一化，`%/_/*` 普通字符。`cursor` 为 opaque ASCII `spp1` token
  (<=4096 bytes)；`cursor=` 显式空值与损坏/篡改/非法 key/超长一样 `400
  invalid_cursor`；版本 `sppN` N!=1 `400 unsupported_cursor_version`；cursor
  token pin 不等于 loaded 为 `409 snapshot_mismatch`（message 明确为 cursor
  snapshot pin mismatch，区别于 request pin/加载代不匹配）；不同 prefix 为
  `409 cursor_prefix_mismatch`。cursor 只作 continuation binding，adapter 原样
  转发不解析/不重算；无密钥 checksum 只作完整性/binding 验证，不是授权或
  服务签发证明；200 响应若 `next_cursor` 与输入 cursor 字节相同则 `500
  internal`。
- **成功响应闭集**：`docs/api/schemas/symbol-name-prefix-pages-response.schema.json`
  定义 9 字段：`snapshot_id,prefix,limit,continuation,entries,outcome,
  next_cursor,global_no_match,work`。`entries[]` 为闭集 6 字段 identity
  （`symbol_id,name,scheme,kind,lang,container`），严格 `(name UTF-8 bytes,
  symbol_id)` 升序，同名不同 ID 不合并，不 join/filter location；`symbol_id`
  是 JSON integer 并保留完整 signed i64 wire 精度 `-2^63..=2^63-1`，不强制
  正数、不是 IEEE-754 safe-integer-only 契约。`outcome` 仅 `exhausted|
  truncated`；只有 `truncated` + 恰 `limit` entries + `candidate_rows_accessed
  == limit+1` 才可携带 `next_cursor`，terminal 必为 null；无 total/exact 声明，
  不虚构 complete/truncated 字段；adapter 序列化前 fail-closed 校验耦合，
  不一致 `500 internal`。`global_no_match` 仅首屏（`continuation=false`）空
  exhausted 为 true；续页空 exhausted tail 为 false。`work` 闭集 16 字段
  （algorithm/cursor_version/limit/continuation、key lookup/same-name/range
  probes/rows/VmStep、candidate_rows_accessed/entries_returned/sqlite_vm_steps），
  强制各行/段/步数关系与 `candidate_rows_accessed <= limit+1`。固定响应字节
  上限 `2097152` bytes，超限 `413 response_too_large` 脱敏 error envelope
  （无 entries/work/next_cursor，无部分 200）；storage/序列化/invariant 失败
  `500 internal` 脱敏（不泄 SQL/路径/环境/库原文）；503 `busy` 沿用共享 admission。
- **Capabilities/schema 契约**：默认 capabilities 由 #315 的 36/34/76 变为
  **37 endpoints / 35 features / 76 limits**（三条独立可选 mount 路由全注册时
  最多 40/38/76）；`endpoints` 增加 `/api/v1/symbols/name-prefix/pages`，固定
  feature `symbol_name_prefix_pages=true`，新闭集 detail `symbol_name_prefix_pages`
  （enabled/endpoint/http_only_opt_in=true/retained_router_supported=false/
  limit_default=20/limit_max=100/prefix_max_bytes=4096/cursor_max_bytes=4096/
  cursor_version=1/response_bytes_max=2097152/outcomes=["exhausted","truncated"]/
  cursor_binding 五项/work_fields 16 项/candidate_rows_max_formula="limit+1"/
  limitation）；顶层 `limits` 仍 76 项不新增 key，旧 #228 caps/response 保留。
  `openapi-v1.yaml` 增加 GET/HEAD path、参数、200/400/409/413/500/503 与错误码；
  `error.schema.json` 沿用既有错误码（无新造 code）。
- **测试与证据**：`crates/xref-server/src/lib.rs` 单测覆盖 typed 错误映射、
  cursor 回声/internal、200 页耦合 invariant 与 2 MiB 413 脱敏；
  `crates/xref-server/tests/symbol_name_prefix_pages.rs` 真实匿名 Git A/B +
  真实匿名 SCIP cpp-dual A/B + 独立 SQLite oracle + #318 library 逐字段/序列化
  字节 parity + 真实本地 TCP + 严格 query/错误优先级/HEAD/旧路由/no-write；
  synthetic dense 10k/100k 通过真实 HTTP output cursor 全量遍历（10000→101 页
  10020 identities；100000→1001 页 100020 identities，limit=100），每页候选
  <=101，10k/100k 实测首屏 1123 VM steps、纯同名 continuation 恒 1130、bucket
  末尾跨段 1146，深页不随已访问前缀线性增长；高 i64 ID（>2^53/i64::MAX
  邻域）后接低 ID 后继 name 跨桶 K/K+1 与 i64::MIN/负/0/2^53+1/i64::MAX
  JSON 十进制精度均有测试；>5000 长 name 有界 cursor、>2 MiB name 413。
  `tools/test_api_v1_schema.py` 新增 `check_symbol_name_prefix_pages_data_semantics`
  独立 semantic checker/负控、`SymbolNamePrefixPagesSchemaContractTest` 与
  `SymbolNamePrefixPagesHttpSchemaTest`（实际 `xref serve` 进程 + 真实 TCP +
  真实匿名 Git A/B + 注入 dense 10k/高 i64 低后继/Unicode/长 name/2 MiB 超限行
  + 独立 SQLite oracle 对拍、旧路由/capabilities/no-write）。不宣称 Android17
  全树性能或 retained/CLI/MCP/context/Web 支持。

## 8.17 `openxref_symbols_prefix_pages`（#320 MCP 固定快照符号名前缀显式可恢复续页）

独立只读 MCP stdio 工具，薄适配 #319 normal loaded-snapshot
`GET /api/v1/symbols/name-prefix/pages`；不修改旧
`openxref_symbols_prefix` Top-K、其它 MCP tools、旧 HTTP/库/context batch/
retained/default serving/Web/索引格式，SDK discovery 恰新增一项（当前 29）。
闭集 schema：required raw 非空 `snapshot_id` 与 literal UTF-8 非空 <=4096
UTF-8 bytes 且无 NUL 的 `prefix`（不 trim/大小写折叠/NFC-NFD 归一化），
optional omitted-only strict integer `limit` 1..=100 default 20（never
clamped）与 optional omitted-only 非空 ASCII opaque `cursor` <=4096 bytes。
非法/未知/重复/边界外结构参数（含空/空白 pin、空/NUL/超长 prefix、非法
limit、空/非 ASCII/超长/wrong-type cursor、offset/page_size/mount/budget/
URL/root/repo/commit 与 duplicate JSON key）本地 typed 400 `bad_request` 零
backend GET；结构合法恰一次 GET，query 顺序 `snapshot_id,prefix[,limit]
[,cursor]`、各一次编码、cursor 原样透传不解析/不重算/不当授权，无 capability
preflight/retry/auto-pagination/re-pin/fallback。成功闭集 9 字段 response
直接作为 `structuredContent`/`response`（无 wrapper，text JSON 相等），
fail-closed 校验 pin（200 wrong pin -> typed 409 `snapshot_mismatch` +
re-pin hint）、prefix/limit/continuation echo、6 字段 entries（完整 signed
i64 JSON integer wire 精度，含负/0/>2^53/i64::MIN/MAX；prefix membership；
strict `(name UTF-8 bytes, symbol_id)` 顺序与唯一 ID）、outcome/next_cursor/
global_no_match 耦合、16 字段 keyset work 全部 probe/row/VM-step/candidate
关系，以及 next_cursor 与输入 cursor 原始字节相同 -> typed internal（不解析
输入，合法重放仍接受）。旧 Top-K 5 字段 200/HTML/invalid JSON/畸形/缺失/
额外字段 typed internal 不降级；backend typed 400/409/413/500/503（含旧
server 404）原样透传 `_meta.http_status`/retryability 且不重试；413
`response_too_large` 无 entries/work/next_cursor；500 内部错误不泄露库/SQL/
路径原文。annotations：readOnlyHint=true、destructiveHint=false、
idempotentHint=true、openWorldHint=false（cursor 无状态可重放）。

测试：`crates/xref-cli/tests/mcp_symbols_prefix_pages_serve.rs` 覆盖真实匿名
Git A/B 与提交的匿名 SCIP cpp-dual A/B + actual TCP `xref serve` + raw
MCP stdio + 独立无分页 SQLite oracle + 直连 HTTP 逐字段对拍，dense 10k/100k
真实 output-cursor 全量遍历（10,020/100,020 identities、101/1,001 页，首屏
1123、纯同名 continuation 1130、跨桶 continuation 1146 SQLite VM steps 与
10k/100k 一致、候选 <=101）、同名高 i64 ID 后低 ID 后继 name 跨桶 K/K+1、
完整 signed i64 wire 精度、Unicode/percent/space/NFC/NFD/max scalar、旧 pin/
重放/换 page size、空首屏/空尾、长 name/>2 MiB 413、local 400 零 GET 精确
计数、typed pass-through、old 404/legacy 200/HTML/畸形 response matrix、
cursor echo fail-closed、no-write；`tools/test_api_v1_schema.py` 的
`SymbolNamePrefixPagesHttpSchemaTest` 追加 actual `xref serve` + `xref mcp`
的精确 2,097,152/2,097,153 响应字节边界（合法最大边界 200 与 text JSON 等长、
+1 字节 413 无 partial/重放一致）与真实 Git/SCIP/dense 共享 fixture；
`tools/verify_mcp_sdk_interop.py` 官方 SDK 1.27.0 真实 Git A/B 首屏/续页/
错 pin/本地 400 零请求（29 tools、131 checks、A=156/B=146），
`tools/verify_mcp_real_project_report.py` 保留 #301..#315 27-tool 与
#316..#319 28-tool 历史档位并仅对当前 29-tool clean binary 接受新集合。
