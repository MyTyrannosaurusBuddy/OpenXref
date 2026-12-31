# 真实公开工程自适应 Agent 工作流 A/B 证据（#276）

本文件交付 #42 roadmap 的实际使用收益证据缺口测量：在 `#160` 已冻结的同一
公开 Linux v6.12 `kernel/sched/` 七文件切片（另加同 commit 真实
`kernel/sched/rt.c` 作为 generation B）上，执行两个**真正等价且自适应**的
直接 loopback HTTP 工作流对照（plain HTTP arm vs mixed context arm）。
本票只做测量：不增加产品功能，不修改生产 HTTP/context/MCP/CLI/Web/API/
schema/index 行为，不使用模型/付费 API/私有 AOSP，不读取私有数据。

## 固定语料、真值与独立 oracle

- 复用 `docs/data/linux-v6.12-sched.manifest.json` 与
  `tools/real-project-mcp-workflow.tasks.json` 的冻结公开 corpus：
  `torvalds/linux` tag `v6.12` commit
  `adc218676eef25575469234709c2d87185ca223a`。
- Generation A：7 个 `kernel/sched/` 真实文件，共 **801,013 bytes**，
  slice digest `fdcaa89fe26e298babbce094a596b5930b7d0e2f63c63848bfab6e87cc974d06`；
  逐文件 bytes / SHA-256 / Git blob SHA-1 固定在 corpus manifest，并在真实执行时
  逐个重算校验。
- Generation B：A 的 7 个相同 blob 加同 commit 真实 `kernel/sched/rt.c`
  （`71,618 bytes`，SHA-256
  `7ce06c71ee32631462e305b2055db6add0d31bc278a50f0ab05fa77ed2d1fcb1`，
  Git blob SHA-1 `172c588de54270be8a402908dc6343681a91ded7`）。
- 冻结任务与 oracle：
  `tools/agent-workflow-ab.tasks.json`
  （schema `openxref-agent-workflow-ab-tasks-v1`）。任务真值/期望坐标/原始行/引用
  来自 **raw pinned Git blob**（`git show` 与原始字节 SHA-256/Git blob SHA-1）
  以及 `docs/data/linux-v6.12-sched.manifest.json` 的 `golden` 原始坐标
  （`migration.detach_tasks.def`、`schedutil.sugov_update_single_freq.def`、
  `direct_call`、`function_pointer_assignment`）；没有用待测 API/MCP 输出反推
  真值。任务 2 复用 #160 W1 已冻结真值（`prefix_location_file_refs_chain`）。
- 索引：同一个 clean baseline binary 先建 A 得到 `pin_a`，再向同一 index 目录
  建 B 得到 `pin_b`，两者必须不同。任务全部使用显式 `pin_a`；报告记录 A/B
  `capture_commit`、7/8 文件、逐文件 blob 哈希、`pin_a`/`pin_b` 与 clean
  `build-info`（`dirty=false`）。
- L1 tree-sitter heuristic 证据（xref/refs/location）只按 raw blob 坐标/行/切片
  对拍，并在报告与限制中明确标注为 heuristic，不提升为已证明语义引用/关系
  真值；stored SCIP relationships 语义范围记为 **unknown/不声称**。

## 冻结的等价自适应任务

### 任务 1：`search_select_file_xref`

固定参数/规则先于运行冻结在 tasks manifest：

1. Phase 1（两 arm 相同）：`GET /api/v1/search?snapshot_id=<pin_a>&q=detach_tasks&limit=100`。
2. 选择规则仅作用于**实际 phase-1 响应**：在 `hits` 中要求
   `kind=="match"`、`text` 匹配 `^\s*static\s+int\s+detach_tasks\s*\(`、
   `text[start_character:end_character]=="detach_tasks"`，恰好匹配 1 条；从该命中
   派生 `path`、`line0=start_line`、`character=highlight_start`，不读取 oracle
   或注入已知候选。固定半开窗口策略 `start_line=max(0,line0-4)`、
   `end_line=line0+8`（真实结果 `kernel/sched/fair.c` line0=9500，窗口
   `9496..9508`，xref 点 `9500/11`，目标 raw 坐标
   `bytes 262449..262461, chars 11..23`，与 manifest golden 一致）。
3. Phase 2：
   - plain HTTP arm：并行两个 GET
     `/api/v1/file`（窗口）+ `/api/v1/xref`（点）；
   - context arm：一个混合 `POST /api/v1/context`
     `items=[{kind:file,...},{kind:xref,...}]`；
   - 请求均携同一 confirmed `snapshot_id=pin_a`。
4. 计数：HTTP arm **3 requests / 2 dependent phases**（1 search GET 后并行 2 GET）；
   context arm **2 requests / 2 phases**（相同 search GET 后 1 个 context POST）。
   验证器要求 phase 2 两个 GET 时间区间真实重叠，禁止把普通 arm 强制串行成
   3 个阶段或虚增请求。

### 任务 2：`prefix_location_file_refs_exact_pages`

复用 #160 W1 冻结真值，固定参数/规则在 tasks manifest：

1. Phase 1（两 arm 相同）：
   `GET /api/v1/symbols/name-prefix?...&prefix=sugov_update_single_freq&limit=20`；
   从实际响应按 exact `name/scheme=l1/kind=function` 唯一选择候选（不允许
   自动猜歧义；`symbol_id` 由实际响应提供，不冻结、不塞 oracle）。
2. Phase 2：HTTP arm `GET /api/v1/symbols/location` vs context arm 单 item
   `POST /api/v1/context [symbol_location]`；从各自实际响应派生
   `path=kernel/sched/cpufreq_schedutil.c`、raw line 391（line0=390，UTF-16
   chars 12..36）、半开窗口 `388..396`。
3. Phase 3：HTTP arm 并行 `GET /api/v1/file` + `GET /api/v1/refs?limit=1&exact_path=...`
   第一页；context arm 一个 `POST /api/v1/context [file, refs(exact_path,limit=1)]`。
   第一页必须返回真实 **exact_path v2 cursor**（`refs1:` + hex JSON，`v=2`、
   `exact_path`、`snapshot_id`、`symbol_id` 绑定）。
4. Phase 4：两边都必须**显式携带 phase-1 实际返回的 `next_cursor`** 做续页：
   HTTP arm `GET /api/v1/refs?...&exact_path=...&cursor=<next_cursor>`；
   context arm `POST /api/v1/context [refs(exact_path,limit=1,cursor=<next_cursor>)]`。
   两边都计入**同等 2 个实际 refs 页**（每页 1 条引用：445 call、853 reference，
   坐标/行与 raw blob 和 manifest golden 一致）；禁止把对照/验收附加 calls 计为
   workflow round-trip，禁止重复取同一数据制造基线劣势。
5. 计数：HTTP arm **5 requests / 4 dependent phases**（1+1+并行2+1）；
   context arm **4 requests / 4 dependent phases**（1+1+1+1）。

## 测量、raw body 绑定与 timing 口径

- 每条 workflow 请求真实记录：`phase`、`step`、`method`、完整 `path`（含 query）、
  解码后的 `params`/POST JSON body（含固定 `snapshot_id`）、`depends_on`、HTTP
  `status`、`request_body_bytes` / `response_body_bytes` 与 SHA-256、相对 workflow
  起点的 `started_ms/ended_ms/duration_ms`。HTTP header 字节不计入 body bytes。
- **报告 schema v2 raw response body 绑定**：报告顶层新增
  `raw_response_bodies`，按响应 SHA-256 去重保存**完整原始 response body**
  （`bytes` + `encoding`: 严格 UTF-8 或 base64 + 完整 `body`，要求 canonical
  compact JSON wire representation，覆盖全部 workflow exchanges 与 validation
  steps；本轮归档 12 个去重 body）。验证器逐交换/逐
  validation 重算真实 byte length 与 SHA-256，解析 JSON，并把解析后字段严格绑定
  到结构化 `observed` 证据（search/prefix/location/file/xref/refs page1/page2/
  context items）以及 validation parity；拒绝：
  - 报告内同一 SHA 对应不同长度（或声明的 length 与存储 raw body 不匹配）；
  - 同 SHA 内容被改、hash 伪造、raw body 缺失/截断/不完整；
  - raw body 解析字段与 observed 证据不一致；
  - 同一确定性同 pin 请求（相同 method/path/params/body）产生矛盾响应；
  - schema v1（未绑定 raw body）的旧 #276 报告被当作 v2 接受。
  因此协调修改 response bytes（仅改长度/聚合/比较结论）不再能翻转 bytes 结论
  而通过验证。
- **context batch envelope 完整性绑定**：producer 与 verifier 对每种 context
  step（`context_file_xref`、`context_symbol_location`、
  `context_file_refs_page1`、`context_refs_page2`）都严格校验既有
  `POST /api/v1/context` 200 batch 契约（不修改产品 schema）：
  - 顶层闭集 `schema_version=1`、精确 `snapshot_id=pin`、`complete`、
    `partial_reason`、`limit_status`、`response_bytes`、`work`；
  - `complete=true` 必须 `partial_reason=null`、`limit_status={hit:false,kind:null,limit:null,used:null}`、
    `work.skipped_items=0`；`complete=false` 必须非空 `partial_reason` 且
    `limit_status.hit=true`，`kind/limit/used` 匹配固定 batch 预算常量
    （deadline 5000 / request_work_bytes 8388608 / response_bytes 2097152）与
    范围；
  - `items` 数量/顺序、每项 `index==i`、`kind` 与请求顺序一致、success/error
    wrapper 闭集、`error` 闭集（`batch_limit_exceeded`/`batch_deadline_exceeded`
    的 retryable/limit 规则）；
  - `work` 闭集与固定 `budget`、`items_requested==len(items)`、
    `successful+failed+skipped==items_requested`、
    `items_processed==successful+failed`、各 kind `*_items_ok` 与成功 wrapper
    计数一致、`file_bytes_read` 范围，`response_bytes` 精确等于 raw body 字节数。
  - refs item 自身 `data.complete=false` / `next_cursor`（合法单页 partial）保持
    为完整 batch `complete=true` 内的正常数据，不误判为 batch 中止。
  - 真实合法预算中止（完整合法 `complete=false` envelope）由 producer 保留原始
    response 与 exchange/raw body，并诚实输出 `status=partial`、
    `result_category=partial`、`error.code=context_batch_partial`（顶层 report
    `ok=false/status=failed`，不是 correct）；结构/一致性错误（如 `complete=true` 配
    `limit_status.hit=true`、错误 item index/count/work partition/limit_status/
    response_bytes/error wrapper）producer 保留失败分类（`status=failed`,
    `error.code=context_batch_invalid`）不伪造成功。verifier 对合法 partial raw
    body 接受诚实非成功分类（返回 verification `ok=true` 且
    `benchmark_status=failed`、`benchmark_ok=false`），拒绝把合法 partial 或
    等长 `complete:true→false` + `limit_status.hit:false→true` 篡改（保持长度/
    重算 SHA 并替换该确定性请求全部 20 处引用）标成成功/correct；结构矛盾/
    错误 index/work partition/limit_status 直接以 `context_batch_invalid` 拒绝。
- 连接/缓存/并发政策两边一致：每请求新建 loopback HTTP/1.1 连接
  （`Connection: close`，不复用 keep-alive）、无重试/重定向/压缩/客户端响应
  缓存；phase 串行，含 2 个请求的 phase 用两个 barrier 同步线程并发；一次只跑
  一个 workflow unit；server 先经独立 warmup 预热。
- 固定 seed 276；`--warmup 2` 丢弃预热 pass；`--repeats 20` 个 measured
  repeats，每个 repeat 对 `(任务, arm)` 4 个 unit 做
  `random.Random(seed + repeat).shuffle` 固定种子交错，报告记录逐 repeat 顺序。
- **真实 timing 边界与噪声契约**：
  - 每个 exchange 记录 `started_ms/ended_ms/duration_ms`（HTTP 请求自身边界）；
  - 每个 phase 记录 exchange span `started_ms/ended_ms/duration_ms`，并单列
    `completed_ms`（phase 请求/线程执行器真正返回的相对时间）与
    `completion_latency_ms = completed_ms - ended_ms`（线程完成/调度/回收开销）；
  - 每个 arm result 记录 `workflow_started_ms=0`、`workflow_ended_ms=task_ms`、
    `last_phase_ended_ms`、`last_phase_completed_ms`、`workflow_overhead_ms`
    （最后 phase 完成后的后处理开销），并满足
    `task_ms = last_phase_completed_ms + workflow_overhead_ms`；
  - `scheduling_noise_ms = sum(phase.completion_latency_ms) + workflow_overhead_ms`；
    阈值 **10 ms** 仅作可见分类：`<=10 ms` 为 `normal`，`>10 ms` 为
    `noisy_scheduling`；`hard_rejection=false`，**不剔除/不裁剪/不篡改样本**，
    所有样本仍进入 `task_ms` 与 p50/p95；报告逐 arm/overall 暴露噪声计数与
    `exclusion_policy: none; all measured samples are retained and included in task_ms/p50/p95; noisy_scheduling is a comparability flag only`。
    验证器用同一规则重算 classification/聚合，接受诚实的高 overhead 样本；
    但拒绝算术不一致、隐藏/伪装成请求时间的额外时间、篡改 samples/p50/p95 或
    伪造 classification。
  - `task_ms` **排除** setup/index/capture/server start、warmup、validation HTTP
    与测量基础设施；报告单列 `setup`、`warmup`、`validation`（均带 `excluded_*`
    标记），给出全部原始样本及 p50（偶数取中位平均）/p95（nearest-rank）。
    这是本机 loopback warm 诊断，不是生产 SLO。
- **bytes 只是 proxy**：不运行 tokenizer，不估算/不声称 LLM token 用量、token
  savings 或推理性能，也不承诺 context arm 一定更快；负收益或零收益按实测
  诚实输出。
- 有效证据对拍：`correct_evidence_rate` = 两边所有 repeat 的 raw-oracle
  evidence checks 命中率；`correct_reference_citation_rate` = 任务 2 两边
  实际返回 refs 引用按顺序对 raw oracle 的正确率。分类 taxonomy 为
  `correct/partial/missing/extra/unknown/failed`，失败/partial/unknown 保留在
  报告结构与计数中，不伪造成功。本票正式运行两个任务两边 80 个 measured
  workflows 全部 `correct`（0 failed/partial/unknown/extra/missing）。
- 不包含 MCP SDK stdio arm，因此不报告 MCP protocol bytes（MCP envelope 与
  HTTP payload 不混算）；只测直接 HTTP arm vs context arm。报告/文档/脚本不
  包含私有或宿主绝对路径（验证器扫描并拒绝可疑 private/host/temp 路径）。

## 验证器与正/负控

- `tools/verify_agent_workflow_ab_report.py`：
  - 正控：验证归档报告与 tasks manifest 对 raw-Git/manifest golden oracle 的
    一致性、每 repeat 每请求字段/顺序/依赖/phase/并行重叠/固定 pin/显式
    exact_path v2 cursor 续页/bytes/time 算术/聚合 p50/p95/schedule 确定性/
    raw response body 精确 length+SHA-256+JSON 解析+observed 证据绑定/
    确定性请求响应一致/每种 context step 完整 batch envelope 及 work partition/
    response_bytes/items index/kind/ok 绑定/setup-warmup-validation 独立计数/
    验证 parity/无 token 夸大声明/无私有路径；高 overhead 诚实样本按同一规则
    得到 `noisy_scheduling` 并通过；合法 context batch partial/abort 保留原
    response 且诚实分类为 partial/failed（非 correct）时验证通过并报告
    `benchmark_status=failed`；refs 正常内页 partial 不误报。
  - 负控（均拒绝）：错 pin（请求 params/path/observed/index pin 等）、漏页
    （缺 page2 exchange 或 observed 只有 1 页）、重复回填（page2 引用复抄
    page1）、不同 oracle（报告或 tasks manifest oracle 篡改）、基线串行
    （HTTP phase2 变 3 阶段或并行 phase 时间不重叠）、虚增/重复请求、错误
    request/response byte accounting、协调修改 response bytes/聚合/比较翻转
    bytes 结论、同 SHA 不同长度/内容篡改/hash 伪造/raw body 缺失截断/body 与
    observed 不一致/确定性请求响应矛盾、**等长 raw body
    `complete:true→false` + `limit_status.hit:false→true` 篡改（重算 SHA/
    长度、替换确定性请求全部 20 处引用）**、context batch `complete/partial_reason/
    limit_status` 耦合矛盾、错误 item index/count/kind/order、work partition/
    per-kind 计数/budget/file_bytes_read/response_bytes 矛盾、非法 item error
    wrapper、合法 partial raw body 仍标 correct、validation/warmup/setup 混入
    任务计数、错误 task_ms/duration/phase overhead/completed_ms/p50/p95/samples、
    伪造 timing_quality、隐藏为请求时间的额外时间、bytes 比较方向造假、伪造
    成对等价/证据分类、二进制 dirty/corpus hash 篡改、旧 v1 unbound schema、
    私有/宿主路径泄漏、夸大 token savings/移除 proxy-only 声明等。
  - 兼容历史 #160：`verify_agent_workflow_ab_report.py --report
    docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json` 自动委派既有
    #160 验证器（输出 `mode: historical_160_compat`，7 任务），并明确输出
    `evidence_binding.raw_response_bodies_embedded=false` 与
    `raw_body_verification_scope`，声明该历史报告仅由旧验证器验证、**未被本 v2
    验证器独立 raw-body 取证绑定**；原 `tools/verify_mcp_real_project_report.py`
    与 #160 归档报告/任务清单保持不变，旧 #160 报告原样通过。
- `tools/test_bench_agent_workflow_ab.py`（41 tests）：manifest/oracle 独立性与
  篡改负控、自适应规则/窗口/exact_path cursor 单测、合成 loopback fake HTTP
  smoke（合成 phase-1 命中路径/坐标与 Linux oracle 不同，证明 phase 2 真正按
  实际响应构造且 HTTP phase 2 并行重叠；合成任务 2 证明 location 与两页
  cursor 链接；延迟完成 transport 证明真实高 overhead 被诚实记录和分类；
  fake server 合法预算中止/非法 envelope 证明 producer 保留原响应并分类
  partial/failed）、真实归档报告正控、高 overhead 噪声正控、P1 协调字节篡改/
  raw body 完整性/确定性响应矛盾/旧 v1/私有路径负控、P2 等长 context batch
  envelope 篡改/错误 index/count/work partition/limit_status/error wrapper/
  合法 partial 标 correct 负控、合法 partial 诚实分类正控、refs 内页 partial
  正控、producer validator 接受真实归档 complete batch 正控、全部既有负控
  矩阵、timing 伪造负控、CLI 边界（拒绝覆盖已有文件/dangling symlink、错误
  repeats/corpus/parent/binary）、历史 #160 兼容。
- 生产代码（Rust/Web/API/schema/index）零改动；CI 既有 package job 的
  `Adaptive agent workflow A/B verifier, harness and synthetic smoke tests`
  步骤运行 `python3 tools/test_bench_agent_workflow_ab.py -v`，三平台既有
  Rust/Web/macOS 门保持不变。

## 归档报告与真实执行结果

- 机器可读报告：
  `docs/data/agent-workflow-ab-linux-v6.12-06ac8ac.results.json`
  （schema `openxref-agent-workflow-ab-benchmark-v2`，1,303,350 bytes，
  `raw_response_bodies` 12 个去重原始 response body）。本轮 reviewer 剩余 P2
  修复只加强 producer/verifier 的 context batch envelope 完整性与 partial
  分类校验（schema 保持 v2；归档报告全部 context bodies 实际均为
  `schema_version=1, complete=true, partial_reason=null, limit_status.hit=false`
  且 work partition/response_bytes 合法，已通过新 verifier），因此未无故重跑
  大报告，未修改归档报告与任务范围。
- Clean builder：在临时 clean clone 的 baseline
  `06ac8ac6a782ac0d877baa72725538986e7946ea` 干净源码树重新构建 clean release
  binary（`build-info` `version=0.1.0, commit=06ac8ac6a782ac0d877baa72725538986e7946ea,
  dirty=false, index_format=22`；临时 build 产物已清理，不修改主工作树）；
  Windows 归档 binary SHA-256
  `e8d589771c4e5fd27d36d1d9d1a6beab316315cc80fcaaf917779f7911df90ed`
  （23,262,208 bytes）；报告记录 `repo_head=18d2dffd4ac5fa951352c0bc112e1558ef9ddfd9`。
  真实运行使用 `--fetch --repeats 20 --warmup 2 --seed 276`，A/B pin 不同
  （`gen-1798609462259` / `gen-1798609464966`），`corpus.source=fetch`。
- 运行环境：共享基准主机（平台/环境详情已脱敏），Python 3；Linux x86_64
  上复跑关键测试与新/旧报告 verifier 均通过（本轮未另重新生成归档报告）。

Windows 归档运行（20 measured repeats，每任务每 arm 20 个样本）：

| 任务 | arm | requests / phases | 每次 workflow response body bytes | p50 ms | p95 ms | 结果分类 |
|---|---|---:|---:|---:|---:|---|
| `search_select_file_xref` | http | 3 / 2 | 3,925 | 6.417 | 18.964 | 20/20 correct |
| `search_select_file_xref` | context | 2 / 2 | 4,578 | 5.251 | 16.877 | 20/20 correct |
| `prefix_location_file_refs_exact_pages` | http | 5 / 4 | 3,599 | 5.648 | 39.159 | 20/20 correct |
| `prefix_location_file_refs_exact_pages` | context | 4 / 4 | 5,477 | 3.997 | 20.202 | 20/20 correct |

- 两边 80 个 measured workflows 全部 `correct`：`correct_evidence_rate=1.0`，
  `correct_reference_citation_rate=1.0`；失败/partial/unknown/missing/extra
  均为 0；本轮 `noisy_scheduling_workflows=0`（所有样本仍按契约保留，不裁剪）。
  提出请求总数 HTTP=160 vs context=120（每次 workflow 少 1 个请求），phase 数
  两边相同（2 / 4）；总 request body bytes HTTP=0 vs context=21,220；总 response
  body bytes HTTP=150,480 vs context=201,100。
- **本机实测 context arm 返回的 response body bytes 反而更多**（任务 1 +653 B，
  任务 2 +1,878 B；context envelope/work 元数据等开销），且 POST request body
  也更多；即 byte 收益为**负**，报告如实输出
  `context_returns_fewer_response_bytes=false`。这是单次本机 warm 诊断测量，
  不声称 LLM token 收益或推理性能，也不保证更快。
- 其它独立计量：`setup`（corpus fetch/校验 + A/B capture + 两次 `xref index` +
  `xref serve` 健康等待）Windows 共 21,225.840 ms；`warmup` 2 passes/8 units/
  28 requests 独立记录；`validation` 8 个直接 GET parity 校验请求、7,524
  response body bytes、34.006 ms，全部单独列账并从任务 request/byte/latency
  计数排除；每条 workflow 请求的 raw response body、method/path/params/phase/
  depends/bytes/time 均保存在报告 `tasks[].repeats[].arms[].exchanges` 与顶层
  `raw_response_bodies`。

## 复跑命令

```bash
# 1) 干净源码树构建 baseline（有未提交/未跟踪文件时 build.rs 会把 binary 标为 dirty）
cargo build --release --locked -p xref-cli

# 2) 真实公开语料运行（--fetch 从 raw.githubusercontent.com 按固定 commit 下载并校验
#    全部 bytes/SHA-256/Git blob SHA-1；离线可用 --corpus DIR 指向已预置的 7+rt.c）
python3 tools/bench-agent-workflow-ab.py \
  --binary target/release/xref \
  --fetch --repeats 20 --warmup 2 --seed 276 \
  --out docs/data/agent-workflow-ab-linux-v6.12-06ac8ac.results.json

# 3) 新报告验证器（同时支持历史 #160 报告；旧 #276 v1 未绑定 schema 会被拒绝）
python3 tools/verify_agent_workflow_ab_report.py \
  --report docs/data/agent-workflow-ab-linux-v6.12-06ac8ac.results.json
python3 tools/verify_agent_workflow_ab_report.py \
  --report docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json

# 4) 单元/合成 smoke/正负控测试（无需网络/MCP SDK）
python3 tools/test_bench_agent_workflow_ab.py -v
python3 tools/verify_mcp_real_project_report.py \
  --report docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json
```

已在本机实际执行（Windows / WSL 关键测试）：

```text
$ python tools/test_bench_agent_workflow_ab.py -v
Ran 41 tests in 13.787s
OK

$ python tools/verify_agent_workflow_ab_report.py --report docs/data/agent-workflow-ab-linux-v6.12-06ac8ac.results.json
{"schema": "openxref-agent-workflow-ab-report-verification-v1", "ok": true, "status": "success",
 "mode": "agent_workflow_ab", "task_count": 2, "arm_count": 2, "checked_repeats": 80,
 "binary_commit": "06ac8ac6a782ac0d877baa72725538986e7946ea", "binary_dirty": false,
 "corpus_commit": "adc218676eef25575469234709c2d87185ca223a",
 "correct_evidence_rate": 1.0, "correct_reference_citation_rate": 1.0,
 "raw_response_bodies_count": 12, "timing_quality": {"threshold_ms": 10.0,
 "noisy_scheduling_workflows": 0, "included_in_primary_latency": true}}

$ wsl.exe ... python3 tools/test_bench_agent_workflow_ab.py -v
Ran 41 tests in 12.545s
OK
```

## 限制与未声称事项

- 七文件真实切片不是完整内核或可编译工程；头文件/类型只覆盖切片内文件；
  L1 tree-sitter heuristic 证据不等同完整语义引用/定义证明，stored SCIP
  relationships 为空且语义范围 unknown/不声称。任务结果按 L1 heuristic
  声明并逐项对 raw blob 坐标/行核验，不夸大为语义真值。
- 仅测直接 loopback HTTP arm 与 context arm；未加入 MCP SDK stdio arm，因此
  不报告工具 RPC 数、MCP protocol bytes 或 SDK/stdio 传输开销。
- 无外部付费 LLM/tokenizer，不评估 LLM 推理质量，不估算 LLM token 数或
  token savings；bytes 仅为 proxy，报告不承诺 context arm 更快，并如实
  归档本机 context arm response bytes 更高的负收益。
- 延迟为单机 loopback warm 诊断（随机固定 seed 交错、相同连接/缓存/并发
  政策、setup/index/warmup/validation 分离），不是生产 SLO；噪声样本按 10 ms
  阈值可见标记为 noisy_scheduling，不裁剪、不剔除，仍进入主统计；高 overhead
  诚实样本被 verifier 接受，只有算术不一致/伪装成请求时间的伪造额外时间被拒绝。
- raw response body 绑定只能证明报告内每个声明的原始响应完整、长度/SHA-256/
  解析字段/observed 证据/确定性同请求响应一致，不能在线重放服务器；context
  batch envelope 绑定只能按既有契约证明报告内 batch envelope 与 raw body/
  observed/分类一致，不证明实际服务器执行过程。合法预算中止/partial 由
  producer 保留原响应并诚实分类，verifier 接受非成功诚实分类而不是标 correct；
  旧 #160 历史报告通过委派旧验证器兼容，其
  `evidence_binding.raw_response_bodies_embedded=false`，**不声称**被 v2
  验证器独立 raw-body 绑定；旧 #276 v1 报告不再接受。
- 临时 capture/index/workdir、clean baseline 构建 clone/产物均在临时目录并清理；
  报告只写新文件或 stdout（拒绝覆盖已有文件/symlink），不修改 tracked 源文件。
