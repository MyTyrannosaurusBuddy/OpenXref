# 真实公开工程固定快照 Agent/MCP 阅读工作流基准（#160）

本文件交付一个可复现的**真实公开工程**固定快照 Agent/MCP 阅读工作流对照：
在 `torvalds/linux` `v6.12` 的七文件 `kernel/sched/` 真实切片（另加同一 pinned
commit 的真实 `kernel/sched/rt.c` 作为 generation B 数据）上，用官方 MCP Python
SDK **`mcp==1.27.0`** 的真实 stdio（`mcp.client.stdio.stdio_client` +
`ClientSession`）调用真实 `xref mcp` → loopback `xref serve --snapshot`，执行
7 个冻结真实代码阅读任务；再用 direct HTTP 逐请求做等价查证。任务真值来自
raw pinned Git blob / `git show` 原始字节，不从待测 MCP/HTTP 输出反推。

该基准不改变生产语义/API/索引行为，不使用外部付费 LLM、不访问私有环境，不覆盖
旧 #76 合成 fixture 报告 `docs/mcp-workflow-benchmark.md` 与既有证据文件。它是
环境诊断基线，不是生产 SLO，也不声称 LLM 推理质量或 token 消耗。

## 固定公开真实语料与两代隔离

- 上游：`https://github.com/torvalds/linux`，tag `v6.12`，完整 commit
  `adc218676eef25575469234709c2d87185ca223a`
- Generation A：`kernel/sched/` 下 7 个真实 tracked 文件（`core.c`、
  `cpufreq_schedutil.c`、`fair.c`、`pelt.c`、`pelt.h`、`sched-pelt.h`、
  `sched.h`），合计 **801,013 bytes**，切片 digest
  `fdcaa89fe26e298babbce094a596b5930b7d0e2f63c63848bfab6e87cc974d06`；逐文件
  Git blob SHA-1/SHA-256/字节数见 `docs/data/linux-v6.12-sched.manifest.json`。
- 语言覆盖：仅 C 源文件与 C 头文件（`kernel/sched/*.c`、`*.h`），由 OpenXref
  内置 L1 tree-sitter C/C++ 解析器产出 heuristic 索引；**无 SCIP/L2 origin**。
  七文件小切片不是可编译内核，切片外头文件/类型缺失；不声称 AOSP/Soong/全树。
- Generation B：复用 A 的 7 个完全相同的真实 blob，仅额外加入同一 pinned
  commit 的真实 `kernel/sched/rt.c`（`71,618 bytes`，SHA-256
  `7ce06c71ee32631462e305b2055db6add0d31bc278a50f0ab05fa77ed2d1fcb1`，Git
  blob SHA-1 `172c588de54270be8a402908dc6343681a91ded7`），不修改任何 A blob。
- `--fetch` 从 raw.githubusercontent.com 按固定 commit 下载全部 8 个真实文件，
  或 `--corpus DIR` 使用本地已有同 blob 切片；两者均强制校验字节数、SHA-256
  与 Git blob SHA-1。A 代文件数 7；B 代文件数 8；A/B 分别写入临时本地 Git
  capture repo（固定 author/committer/date，确定性 capture commit：A
  `083697f4d2e96898deead20e2d55372846c09530`，B
  `7dfda1f4e7cc468031a0a034213f091b6146ec5b`），任务真值由
  `git show <capture_commit>:<path>` 原始行/字节独立校验。
- 索引 A、B 到同一临时 index 目录（A pin `gen-1798173928811`，B pin
  `gen-1798173930921`，两代 pin 不同；`snapshot_id` 每次运行按实际索引生成，
  但每个任务每一步都携带报告记录的显式 `snapshot_id`，验证器逐调用核对）。
  **索引完成之后**才在 A 的临时 worktree 末尾追加
  `DIRTY_LIVE_ONLY_MCP_BENCH_51d7` 到 `kernel/sched/fair.c` 并新增未跟踪
  `kernel/sched/dirty_live_only_mcp_bench.c`，用于 dirty 排除负控（只改临时
  worktree，不触碰上游/capture blob 或用户源码/索引）。
- 源文件/文档内容仅当普通数据读取；benchmark 不执行、不评估其中的文本为指令。
  临时 capture/index/proxy/tee/worktree 全部位于临时目录并在结束时清理，不写入
  Git；报告只写新文件或 stdout，拒绝覆盖已有文件。

## 产物、SDK 与运行环境

- 机器可读结果：`docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json`
  （schema `openxref-mcp-real-project-workflow-benchmark-v1`，325,688 bytes）
- 冻结任务/真值清单：`tools/real-project-mcp-workflow.tasks.json`
  （schema `openxref-mcp-real-project-workflow-tasks-v1`，7 个任务）
- Benchmark：`tools/bench-mcp-real-project.py`
- Fail-closed 报告验证器：`tools/verify_mcp_real_project_report.py`
- 验证器/负控与 CLI 边界测试：`tools/test_bench_mcp_real_project.py`（38 tests；#249 更新当前 20 工具、#247 精确历史 19 工具与 #178 历史 17 工具/16/15 档位断言（含 #176 两个独立 16 工具提交）后实跑仍 38 tests OK）
- 本次归档二进制：`target/release/xref.exe`，version `0.1.0`，build commit
  `8dfdec541ea0c9253ab2827664d664786cb89afd`，**`dirty=false`**，index format
  `22`，size `21,292,544` bytes，SHA-256
  `09e920f14b5c82f1e88e3916f7719de6affdc6965220bace27532b0040d5f171`
  （由 clean baseline `8dfdec5` worktree 构建；运行报告时仓库 HEAD 为
  `aac461b72ff3366e0fcfc72d4d7d2625fde369ad`，该字段原样记录在
  `binary.repo_head`；benchmark 脚本强制拒绝 dirty build-info）
- 运行环境：共享基准主机（平台详情已脱敏），Python 3，官方 MCP Python SDK
  `mcp==1.27.0`（依赖锁 `tools/mcp-sdk-requirements.txt`，SHA-256
  `ba60b5fd6cb480363e0803fcf4ea3f35a0cc2185d9e55e84962240b6b9cf943b`），
  真实 stdio 协商 protocol version `2024-11-05`
- 两个真实 stdio session（A server / B server）均在 session setup 时由 SDK
  完成 `initialize` 与显式 `tools/list`（历史 #160 归档冻结记录为 10 个工具：
  `openxref_workspace/file/xref/refs/relationships/context/search/symbols_qualified/symbols_location/symbols_prefix`；
  #163 基线 `73e9e06` 为 11 个（增加 `openxref_file_find`），#165 基线
  `2ebdf92` 为 12 个（增加 `openxref_file_blame`），#167 基线
  `904bed80...`（及同档实现提交 `c52a390...`）为 13 个（增加
  `openxref_file_history`），#170 基线 `d9ad404...`/`cf28c0f...` 为 14 个
  （增加只读 `openxref_file_diff`，schema 明确要求双 pin 例外），#174 基线
  `27f9d019...` 为 15 个（增加只读 `openxref_directory_history`，schema 要求
  显式原始 `snapshot_id` + 非根 literal `path`；该实际 15 工具报告同档保留），
  #176 两个独立实跑提交 `333fcda7...`/`5773a8cc...` 为 16 个（增加只读
  `openxref_file_history_pages`，两支 `oneOf` 分别 only snapshot_id/path/
  page_size 与 only page_token），#178 起历史工具发现为 17 个（增加只读
  `openxref_directory_history_pages`，同两支 `oneOf` 且与 #176 同为仅有的两个
  `idempotentHint=false` 工具；#178 实现提交 `3a1bd3f6...` 保持历史十七档），
  #245 起新增只读 `openxref_search_ast`（closed schema required snapshot_id/q、
  optional limit 1..=500 default 500、optional opaque cursor）；#247 起当前工具
  发现为 20 个（#249 增加只读 `openxref_file_symbols`，closed schema required
  snapshot_id/path、optional strict u64 limit 0..=18446744073709551615 default
  500、optional boolean include_variables/include_fields，closed #213 4/9 fields；
  既有十九工具全部保留），冻结任务/取样/历史归档不改写，
  verifier 明确区分历史十工具、
  `73e9e06` 十一工具、`2ebdf92` 十二工具、`904bed80...`/`c52a390...` 十三工具、
  `d9ad404...`/`cf28c0f...` 十四工具、`27f9d019...` 十五工具、
  `333fcda7...`/`5773a8cc...` 十六工具、`3a1bd3f6...` 十七工具、#245 六个
  精确实现/修复/验收提交 `0d87b5e...`/`97e6166...`/`5d04209...`/`57087a6...`/
  `1675d6f...`/`c93ee32...` 十八工具（只接受该精确集合，不全局接受任意十八）、
  #247 四个精确实现/修复/验收提交 `1357a561...`/`f37cc1a...`/`b8a0a7d...`/
  `1c1ce90...` 十九工具（只接受该精确集合，不全局接受任意十九）与当前二十工具）。
  SDK 1.27 在首个成功 `call_tool` 内部会惰性拉取 `tools/list` 缓存 schema，
  因此脚本显式在 setup 完成并单列 bytes：每个 session `initialize` 请求/响应
  `154/2,263 B`，`tools/list` 请求/响应 `104/23,189 B`，**0 个 backend HTTP
  请求**；setup 不计入任何任务的 latency、HTTP 计数或协议 bytes。
- 1 个丢弃 warmup pass + **3 个 measured warm repeats**（共 21 个任务 repeat），
  SDK session 在全部任务间复用；A/B 两个真实 `xref serve --snapshot` 使用独立
  进程和独立 loopback 端口。stdio tee wrapper 是透明二进制中继，仅复制
  SDK↔`xref mcp` 的 stdio 字节到临时日志用于协议 bytes 计数，不 mock 响应。

## 协议、HTTP 与计时口径

- **真实链路**：`ClientSession.call_tool` → 官方 SDK 真实 stdio（tee 透明中继）
  → 真实 `xref mcp --backend <recording-proxy>` → 真实 loopback HTTP → 真实
  `xref serve --snapshot <pin>`。每个 SDK `call_tool` 必须且恰好发出 1 个
  backend HTTP 请求；验证器按任务冻结路由/状态序列逐条核对 method、`/api/v1/`
  path、status，任何多请求、重试、preflight 或错误路由都会失败。
- **HTTP 请求计数与真实 body bytes**：RecordingProxy 位于 `xref mcp` 与
  `xref serve` 之间，逐请求记录 method/path/status、精确 request body bytes 与
  response body bytes（不含 HTTP header）。任务 HTTP 总计只统计 SDK 任务调用
  流量；direct HTTP 等价查证流量（不经 MCP/proxy，直接 request 真实 server）单列
  在每任务 `metrics.validation_http` 与 aggregate
  `validation_http_totals_over_repeats`，不计入任务 HTTP 计数/字节与 `task_ms`。
  本归档每个任务的 direct 校验都镜像该任务全部 HTTP 路由（W7 另有 B server 的
  3 个），因此 validation 的请求/body 字节与原任务 HTTP 总计恰好相同、分开列账。
- **MCP 协议 bytes**：tee 日志在每次 `call_tool` 前后字节长度差精确记录 raw stdio
  request/response bytes（含 JSON-RPC framing），与 HTTP body bytes 完全分开；
  `initialize`、`tools/list` schema-cache 与进程启动不计入任务（见
  `sdk.session_setup`）。由于 JSON-RPC request id/progress token 位数随 session
  内调用序号增长，后续 repeat 的协议 bytes 会多出数个字节（例如 `prefix_...`
  三次 repeat 的 protocol request bytes 为 `1613/1613/1620`），而 HTTP body
  bytes 每次 repeat 完全一致；`mcp_protocol_bytes` 随 repeat 逐次累加并在
  artifact 给出，验证器核对逐调用之和。
- **effective_data_bytes**：每次工具有效响应数据的紧凑 JSON 字节数，本归档中
  与对应 HTTP response body 字节相等（例如 `prefix_...` 单 repeat 7,644 B）；
  它只是字节单位，**不是 token 数**，报告不做任何 token 估算。
- **latency**：`task_ms` 从任务第一个官方 SDK stdio 工具调用开始到最后一个任务
  内工具响应完成，**包含官方 SDK/stdio 传输开销**、loopback proxy HTTP 和调用间
  本地 Python 校验；**排除** direct HTTP 校验、server/capture/index 启动、
  truth manifest 校验与 warmup。`sum_sdk_call_ms` 是逐次 `call_tool` 计时的和。
  报告给出 3 个原始样本及 min/median/max 和每次 repeat 跨任务总时；**仅作本机
  环境诊断基线，不是生产 SLO**。
- **结果分类**：报告冻结 `correct/partial/missing/extra/unknown` taxonomy。
  `status=success` 且证据全等的任务记 `result_category=correct`；ambiguity 或
  declaration/definition 缺口的两个任务记 `partial`；负控确认预期 missing/no-hit/
  unresolved/absent（W5/W7）；`extra`（虚构命中/定义/额外泄漏）和伪造 `unknown`
  证据会被验证器拒绝；W4 明确记录语义关系图为 `unknown_l1_only_no_scip_not_claimed`
  而不是语义结论。

## 冻结 7 个真实阅读任务与结果

单 repeat 字节列取第 0 次 measured repeat（HTTP/effective 字节 3 次一致；协议
bytes 及重复汇总以 artifact 为准）：

| 任务 id | 真实阅读工作流 | 结果 / 分类 | `task_ms` min / median / max | `sum_sdk_call_ms` min / median / max | 单 repeat calls / HTTP req / HTTP req+resp bytes / protocol req+resp bytes / effective bytes / validation req(A+B) |
|---|---|---|---:|---:|---|
| `prefix_location_file_refs_chain` | prefix `sugov_update_single_freq` → 唯一候选手动显式选择（`auto_selected=false`）→ location → file 窗口 → refs `limit=1` 两页分页 → standalone refs `limit=20` vs 合并 context `[file, refs]` | `success` / `l1_heuristic_chain` / `correct` | 53.382 / 80.804 / 80.935 | 48.882 / 76.388 / 76.497 | 7 / 7 / 179+7,644 / 1,613+24,289 / 7,644 / 7+0 |
| `ambiguous_conditional_definitions` | prefix `update_load_avg` → 两个条件同名定义均显式定位、不自动猜测 → xref `fair.c:5403:1` ambiguous 2 targets | `partial` / `partial_ambiguous_l1` / `partial` | 28.441 / 50.771 / 77.667 | 26.072 / 48.102 / 74.757 | 4 / 4 / 0+3,617 / 674+11,342 / 3,617 / 4+0 |
| `full_text_search_and_context_batch` | L0 全文字面搜索 `detach_tasks`（7 hits）→ file 窗口 + xref 点分别读取 → 合并 context `[file, xref]` 对比单独响应与 direct POST | `success` / `l0_search_and_context_batch` / `correct` | 22.338 / 24.209 / 46.549 | 19.629 / 21.148 / 42.978 | 4 / 4 / 196+6,163 / 840+16,923 / 6,163 / 4+0 |
| `stored_relationships_l1_absence` | L1-only 切片对 `sugov_update_single_freq` 查 stored relationships（outgoing, limit 20）→ 诚实记录空/complete/coverage；对比 context relationships item | `success` / `l1_no_scip_stored_relationships_empty` / `correct`（语义范围 `unknown` 不声称） | 36.015 / 53.606 / 54.973 | 33.833 / 51.654 / 52.840 | 3 / 3 / 121+1,046 / 588+4,835 / 1,046 / 3+0 |
| `no_hit_unresolved_and_prefix_empty` | 负控：全文 no-hit、prefix no-match、COMMENT 位置点 xref unresolved | `success` / `negative_controls_no_hit_unresolved` / `correct`（missing/unresolved 已确认） | 28.278 / 34.888 / 39.554 | 26.261 / 32.979 / 37.862 | 3 / 3 / 0+526 / 580+3,231 / 526 / 3+0 |
| `declaration_definition_l1_gap` | prefix `__update_load_avg_se` → pelt.c definition 与 pelt.h declaration 显式定位 → 分别 refs → call 点 xref 仅到 declaration、不虚构 definition | `partial` / `partial_declaration_definition_l1_gap` / `partial` | 63.351 / 65.998 / 78.401 | 59.218 / 61.765 / 74.395 | 6 / 6 / 0+3,164 / 997+12,238 / 3,164 / 6+0 |
| `wrong_pin_dirty_and_generation_isolation` | 错 pin typed 409、无回退无数据；dirty worktree 排除；B 代真实 `rt.c` 隔离与跨代 pin 拒绝；全部 direct HTTP 等价 | `success` / `negative_controls_generation_isolation` / `correct` | 42.437 / 105.696 / 115.504 | 36.531 / 98.980 / 108.739 | 11 / 11 / 0+2,778 / 1,974+10,986 / 2,778 / 8+3 |

- 每次 repeat 跨 7 任务总 `task_ms` 原始样本 `[416.961, 419.311, 347.525]`，
  min/median/max = **347.525 / 416.961 / 419.311 ms**（仅本机 warm 诊断）。
- **W1 定位/分页/合并证据**：`sugov_update_single_freq` 选中候选 identity
  `{name, scheme=l1, kind=function, lang=c, container=null}`（本次索引
  `symbol_id=1624`），location raw `kernel/sched/cpufreq_schedutil.c` line
  `391` col `13` → UTF-16 `line0=390, line1=391, start_character=12,
  end_character=36`，bytes `11439..11463`，原始行文本
  `static void sugov_update_single_freq(struct update_util_data *hook, u64 time,`
  SHA-256 `04f28c6b...`；file 窗口 `388..396 / 914` 行，`complete=false,
  truncated=true`（不冒充整文件）；refs `limit=1` 第 1 页 `complete=false,
  evidence_complete=true, next_offset=1` 并有 cursor，第 2 页 `complete=true,
  next_cursor=null, next_offset=null`，逐页汇总 2 条 L1 refs：`line1=445` call
  bytes `13217..13241` 与 `line1=853` reference bytes `23829..23853`（均与
  raw blob 行/切片独立核对，仅为 L1 heuristic 证据）；`refs limit=20` 一次返回
  同两页；context `[file, refs]` 两项 `ok=true`，其 file item 与 standalone
  `openxref_file`、refs item 与 standalone `openxref_refs`、以及 direct GET
  refs / POST context 响应逐字段相等。
- **W2 同名异身份**：prefix `update_load_avg` 返回恰好 2 个精确候选，分别
  location 到 `kernel/sched/fair.c` raw line `4824` col `20` bytes
  `133789..133804` 与 raw line `5235` col `20` bytes `146138..146153`，role 均为
  definition（`#ifdef CONFIG_SMP` 条件定义），显式 `auto_selected=false`；
  xref `fair.c:5403:1`（0-based line0=5403, character=1）返回
  `status=ambiguous, primary_symbol_id=null, candidate_count=2`，两 target
  definition 与上述坐标一致；不自动挑一个定义，判 `partial`。
- **W3 全文/上下文**：搜索 `detach_tasks` limit 100 返回 7 条真实 L0 文本命中
  （`complete=true, truncated=false, next_offset=null`），逐 hit path/line/
  char/UTF-16/highlight/bytes 与 raw blob 字面 oracle 一致，hits SHA-256
  `b08c1911c141912436b23c8c453ade4e7b0497fdd455d51bb9a75d2adfcdfb13`；xref
  点 `fair.c:9455:12`（0-based）解析到 `detach_task` definition
  `fair.c line 9455 start_character=12..23 bytes=261278..261289`（L1 heuristic，
  `via_reference=false`）；context `[file(6081..6088/13684), xref]` 中 file
  item/data 与 standalone file、xref item/data 与 standalone xref、以及 direct
  GET/POST context 响应逐字段相等，`limits.complete=true` 2/2 items。
- **W4 存储关系空与 L1 边界**：`sugov_update_single_freq` outgoing relationships
  limit 20 返回 `edges=[]`, `truncated=false`, `complete=true`，
  `coverage={active_origin:null, by_origin:[], uncovered_snapshot_files:7,
  scip_origins:[]}`；context relationships item 与 standalone/direct 响应相等；
  明确记录 `semantic_relationships_scope=unknown_l1_only_no_scip_not_claimed`，
  不把空 stored edges 当作“无语义边”的证明。
- **W5 负控**：搜索 `NO_SUCH_LITERAL_LINUX_SCHED_MCP_BENCH_9c4e` → 0 hit
  `complete=true`；prefix `ZZZ_NO_SUCH_SYMBOL_LINUX_SCHED_MCP_BENCH` → entries
  `[]` `truncated=false`；`fair.c` line0 0 char 0（SPDX 注释）xref →
  `status=unresolved, primary_symbol_id=null, targets=[], via_reference=false`；
  三者 direct HTTP 响应与 SDK 一致。
- **W6 declaration/definition L1 缺口**：`__update_load_avg_se` 两候选 location：
  `kernel/sched/pelt.c` raw line `306` col `5` bytes `8663..8683` role
  `definition`，`kernel/sched/pelt.h` raw line `5` col `5` bytes `115..135` role
  `declaration`；definition refs `complete=true, references=[]`，declaration refs
  `complete=true` 恰 1 条 `fair.c line0=4833 line1=4834 chars=2..22
  bytes=134147..134167 call origins=[l1]`；xref `fair.c:4833:2` 返回
  `status=resolved, via_reference=true, definition=null`，target 是
  `pelt.h line0=4 start_character=4..24 bytes=115..135 role=declaration`；
  不虚构定义，判 `partial`。
- **W7 错 pin/dirty/另代隔离**：两次错 pin（`openxref_search` 与 `openxref_refs`
  携 `gen-wrong-pin-mcp-real-project-negative-control`）均 `isError=true`,
  `code=snapshot_mismatch`, `retryable=false`, `_meta.http_status=409`, hint 含
  re-pin 提示，无 `response`/`snapshot_id` 数据，direct HTTP 409 body 与 structured
  error 相等。Dirty worktree 后 pinned A 的 fair tail `13670..13684/13684` 行
  与捕获上游 blob 完全一致且不含 `DIRTY_LIVE_ONLY_MCP_BENCH_51d7`；标记搜索 0
  hit；未跟踪 dirty 路径 `openxref_file` 返回 404 `not_found retryable=false`。
  B 代 `pick_next_rt_entity` 搜索恰 2 hit（`rt.c` start_line 1705/1729 bytes
  `40649..40668` / `41201..41220`），file 窗口 `1698..1714 / 2995` 行匹配 raw
  pinned `rt.c`；A 代搜索同一符号 0 hit、A 代读 `rt.c` 404 `not_found`；B pin
  在 A server、A pin 在 B server 均 409 `snapshot_mismatch`；全部 direct HTTP
  状态/响应一致。

## 报告验证器与负控测试

`tools/verify_mcp_real_project_report.py` 为 fail-closed 验证器：校验冻结任务
集合/顺序/truth 与 manifest 一致、每任务每 repeat 状态/分类/`result_category`、
显式 pin（每个 SDK call 必须带 `snapshot_id` 且属于本次 pin）、**逐任务逐调用
精确 arguments 与真值/observed identity 绑定**（prefix/q/limit/path/文件行范围/
xref 点/symbol_id/context items/错 pin 调用等，不允许留下与真值矛盾的调用参数）、
per-task evidence 与 raw-blob truth、direct HTTP 等价 flag、每次 call 恰好 1 HTTP
请求、精确路由与 status 序列、**每个 call 的 GET/query 参数与 arguments 一致，
每个 call 的 request/response body bytes 与 effective_data_bytes 一一绑定到其
唯一 recorded exchange**（非仅总和守恒），direct HTTP validation 亦按顺序与对应
SDK call 的 query/请求响应字节逐项绑定、W1
分页逐页保存上一页实际 `next_cursor` 并核验 page2 同值复用、W6 observed
location `symbol_id` 与 location/refs 调用双向绑定、HTTP 请求/body 字节与逐调用
之和、MCP protocol 字节与 effective 字节分离、validation 流量单独核对、SDK
session setup 10 工具/0 HTTP、SDK 版本 1.27.0/协议版本/依赖锁、clean binary
build-info、corpus A/B hash、capture dirty 排除标记、context merge 边界、
limitations 与 timing min/median/max/重复总计/summary。缺失/重复/额外任务、
伪造计数、伪造 partial/success、错 pin/错证据/错路由/错 status/错 arguments、
交换 per-call bytes、dirty binary、corpus/B 代 hash 篡改、覆盖输出（含 dangling
leaf symlink）、非法 repeats 等均返回 typed JSON 错误和非零退出码；测试不依赖
网络。

已执行（实际输出）：

```text
$ python tools/test_bench_mcp_real_project.py -v
Ran 35 tests in 2.848s
OK

$ python tools/verify_mcp_real_project_report.py --report docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json
{
  "schema": "openxref-mcp-real-project-report-verification-v1",
  "ok": true,
  "status": "success",
  "task_count": 7,
  "success_tasks": 5,
  "partial_tasks": 2,
  "checked_repeats": 21,
  "pin_a": "gen-1798173928811",
  "pin_b": "gen-1798173930921",
  "binary_commit": "8dfdec541ea0c9253ab2827664d664786cb89afd",
  "binary_dirty": false,
  "sdk_version": "1.27.0",
  "corpus_commit": "adc218676eef25575469234709c2d87185ca223a"
}
```

回归（仅新增 tools/docs/CI 测试步骤，不改生产 Rust/Web/API 语义）：官方 SDK
interop 测试 `python tools/test_verify_mcp_sdk_interop.py -v` → 16 tests OK
(skipped=3)；旧合成 MCP workflow 测试 `python tools/test_bench_mcp_workflow.py
-v` → 14 tests OK (skipped=1)；#161 Web 基准测试
`python tools/test_bench_web_reading.py -v` → 23 tests OK。

## 可复跑命令

```bash
python -m pip install -r tools/mcp-sdk-requirements.txt
# 必须在干净源码树构建：有未提交/未跟踪文件时 build.rs 会把 binary 标为 dirty=true
cargo build --release --locked -p xref-cli

python tools/bench-mcp-real-project.py \
  --binary target/release/xref.exe \
  --fetch --repeats 3 --warmup 1 \
  --out docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json

python tools/verify_mcp_real_project_report.py \
  --report docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json

python tools/test_bench_mcp_real_project.py -v
```

- 输出只允许新文件（`--out PATH` 已存在则拒绝并保留原文件；leaf symlink 含
  dangling symlink 也在 resolve 前直接拒绝且不会创建其目标，写入使用 exclusive
  `O_CREAT|O_EXCL` + 可用时 `O_NOFOLLOW`）或 stdout（`--out -`）；临时数据都在
  临时目录并清理。`--corpus DIR` 可离线复用已校验的 8 个真实文件（A 7 个 +
  `rt.c`）；`--fetch` 需要访问公开 raw.githubusercontent.com。
- 验证器支持 `--report PATH`（默认读取仓库内任务清单与 corpus manifest），也
  可显式传 `--tasks` / `--corpus-manifest`；报告重新生成时 pin 与 `task_ms` 会
  随运行变化，验证器按该次报告内部的 pin/truth/计数关系重新校验。

## 限制与未声称事项

- 七文件真实切片不是完整内核或可编译工程；C 头文件/类型只覆盖切片内文件，L1
  tree-sitter heuristic 证据（全文 hits、启发式 refs、declaration/definition 拆分）
  不等同于完整语义引用/定义证明；stored SCIP relationships 为空，语义跨文件关系
  图为 **unknown**，不声称“无语义边”。W2 与 W6 按证据只判 `partial`，不自动猜测
  同名定义。
- 官方 MCP Python SDK 1.27.0 真实 stdio + 本地 loopback recording proxy；无外部
  付费 LLM、无私有环境、无 AOSP/Soong/全树，不评估 LLM 推理质量；stdio tee 只是
  透明字节测量中继。延迟包含声明的 SDK/stdio 传输开销，本机 warm repeats 仅作
  环境诊断，不是生产 SLO。
- `context` 合并对照只覆盖实际支持的 item kinds：`file`、`refs`、`xref`、
  `relationships`；**不声称** `openxref_context` 能合并 `openxref_search`、
  `openxref_symbols_prefix`、`openxref_symbols_qualified`、
  `openxref_symbols_location`、`openxref_file_find`、`openxref_file_blame`、
  `openxref_file_history`、`openxref_file_diff`、`openxref_directory_history`、
  `openxref_file_history_pages`、`openxref_directory_history_pages`、
  `openxref_include` 与 `openxref_workspace` 等不支持工具。
- 历史 #160/#161 归档与冻结任务/取样保持十工具记录；当前执行器工具发现已更新
  为二十九工具（保留 `openxref_file_find`、`openxref_file_blame`、
  `openxref_file_history`、`openxref_file_diff`、`openxref_directory_history`、
  `openxref_file_history_pages`、`openxref_directory_history_pages`、
  `openxref_search_ast`、`openxref_include`、`openxref_file_symbols`、
  `openxref_symbols_substring`、`openxref_files_basename`、#289 新增只读
  `openxref_symbol_details`、#296 新增只读 `openxref_relationship_neighborhood`、
  #298 新增只读 `openxref_mount_file_diff`、#299 新增只读
  `openxref_mount_file_blame`、#301 新增只读 `openxref_mount_file_history` 与
  #316 新增只读 `openxref_search_literal`、#320 新增只读 `openxref_symbols_prefix_pages`）。
  #303 不新增 tool，仅扩展现有 `openxref_files_basename` 的 optional literal
  string `mount`（scoped #300 七字段响应/work 校验，无 mount 时旧五字段行为
  完全兼容；本地结构非法零请求、旧 server 400/五字段诚实 typed 错误）；当前
  为二十九工具，历史 22–28 tool 档位保持不变。
  验证器强制同一固定 binary 的 A/B 两个 session 使用完全相同的 exact
  inventory，并按 binary build commit 绑定：
  `8dfdec541ea0c9253ab2827664d664786cb89afd` 必须为历史十工具，#163 基线
  `73e9e06fa19fde53fbd1777d44d1c625278e2452` 必须为十一工具，#165 基线
  `2ebdf920964877436b646bb089143f81510481a5` 必须为十二工具，#167 基线
  `904bed80bb9c6156386f1c2e3c34602eb6265b30`（及同档实现提交
  `c52a3906af9aa4854b5726b30962cee4fc828e60`）必须为十三工具，#170 基线
  `d9ad404006312621a63d90c5ec948507746433b0`（及同档实现提交
  `cf28c0fe163eca41782773eaaba9fe22db85a9fd`）必须为十四工具，#174 实现提交
  `27f9d019f19f4f19e4c65d229ce2e5752c94c0f5` 必须为十五工具，#176 两个独立
  16 工具提交 `333fcda7eead5586f4345c2d07ad1f51a3195ec6`/
  `5773a8cc898a30f0da4e126aa50fa802099d367f` 必须为十六工具，#178 实现提交
  `3a1bd3f6a79a9d7f44d85acaa893bb8e4f1a1718` 必须为十七工具；#245 六个精确
  历史十八工具提交 `0d87b5e0987ef5540408bc29cc31d6914113b2f9`/
  `97e6166af45e6516814dd545889a6565a5220a7f`/
  `5d042098edf84b2287391a4e50c03587598e8c00`/
  `57087a63df8fa2c5530258aed62fdb73ceabcbce`/
  `1675d6fbb981775fffdfbf8256bd97287a70131e`/
  `c93ee3252492dab0472358b77e0d5761c5fb82a7` 必须为十八工具；#247 四个精确
  历史十九工具提交 `1357a561daa5fe07491127fe28580fd47964bc54`/
  `f37cc1a2644d30f8197a71f09aa8f88b7434cd65`/
  `b8a0a7d220cdd544816d5521159300852d499597`/
  `1c1ce90f88a0c0bb0c9d86979277fdbc162286de` 必须为十九工具；#249 九个精确二十
  工具提交、#251/#252 五个精确二十一工具提交、#253 精确二十二工具提交
  `e3ce794b5dd6a5fa4a382a66cdd78b0d37368989`/
  `8f05066ea69067bf1a7a626403518044aa2bf82f`/
  `c6c61f8115fc0ef929befb61535ac10bf2f16064` 保持历史 20/21/22 档；#289/#293/
  #294/#295 21 个精确历史二十三工具提交（如
  `e37e4135c5d5ac659ab46adcb86b9e52aa6426c9`/
  `c6da53b1242d58a391e2a9c8d8b10cfc836204b2`/
  `8d57ac8870f6de9b09abd1dd1a8da92df77597c7`/
  `71a088e14d2105a7a14376c9ffe462fccb61c1c8`，完整集合在 verifier）保持历史
  23 档；#296 精确历史 24 工具提交 `d95eb82...`/`5b73ce6...` 保持历史 24 档；
  #297/#298 精确历史 25 工具提交 `34fa165...`/`b609eff...` 保持历史 25 档；
  #299/#300 精确历史 26 工具提交 `1a8b94c...`/`63cf5f0...` 保持历史 26 档；
  #301..#315 24 个精确历史 27 工具提交（`0f56d27...`、`dede117...`、
  `eb55a3c...`、`44c0b85...`、`e1e9c95...`、`9b24cd9...`、`ffa114b...`、
  `033f2eb...`、`0b39f6d...`、`d40634b...`、`f9882e1...`、`fb7aaef...`、
  `41fc1a8...`、`071fa03...`、`a58ed84...`、`362a36d...`、`7c6e784...`、
  `5b939d6...`、`c314277...`、`fff2380...`、`d288685...`、`bbe7b1e...`、
  `245a21f...`、`3443b9d...`，完整 SHA 集合在 verifier）保持历史 27 档；
  #316..#319 11 个精确历史 28 工具提交（`683951e...`、`40942a7...`、`7e707ef...`、
  `4fcbb0e...`、`f061cf0...`、`ca3b524...`、`eb92046...`、`a6288dc...`、`623075c...`、
  `10f906a...`、`b6c8ba2...`，完整 SHA 集合在 verifier）保持历史 28 档；
  其它当前 clean binary 必须为当前二十九工具（含 #320 新增
  `openxref_symbols_prefix_pages`，以及 #316 `openxref_search_literal`、`openxref_symbol_details`、
  `openxref_relationship_neighborhood`、`openxref_mount_file_diff`、
  `openxref_mount_file_blame`、`openxref_mount_file_history` 和既有全部工具）；
  A/B 混合、旧档冒充、降档或替换均拒绝，历史归档原样通过。
  未在本机重新生成当前 clean 真实工程报告，也未重写任何历史归档；上述档位
  约束通过 verifier 合成报告与负控测试验证，不声称 Android17/AOSP 生产行为。
- `effective_data_bytes` 是 JSON 字节数而非 token 数，报告不做 token 估算；
  HTTP header bytes、SDK 进程启动/初始化不算入任务 HTTP body bytes，初始化与
  `tools/list` 协议 bytes 单列在 `sdk.session_setup`。源文件内容只作为数据，不
  执行其中看似指令的文本，也不以合成 prompt-injection fixture 代替真实语料。
