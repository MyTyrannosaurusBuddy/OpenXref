# 真实公开工程固定快照 Web 阅读任务基准（#161）

本文件交付一个可复现的**真实公开工程**固定快照 Web 人类阅读流程基准：在
`torvalds/linux` `v6.12` 的七文件 `kernel/sched/` 真实切片上，用真实 TCP
`xref serve --snapshot` + clean shipped Web + 真实 Chromium 执行 6 个冻结阅读
任务，并用独立 `git show` 原始 blob 真值校验 DOM/坐标/源码文本证据、动作数、
请求数与 HTTP 响应字节。该基准**不新增生产功能**，不改生产 API/UI/索引行为，
不是生产 SLO 或人类测时报告。

## 固定真实公开语料

- 上游：`https://github.com/torvalds/linux`，tag `v6.12`，完整 commit
  `adc218676eef25575469234709c2d87185ca223a`
- 切片范围：`kernel/sched/` 下 7 个真实 tracked 文件（`core.c`、
  `cpufreq_schedutil.c`、`fair.c`、`pelt.c`、`pelt.h`、`sched-pelt.h`、
  `sched.h`），合计 **801,013 bytes**，切片 digest
  `fdcaa89fe26e298babbce094a596b5930b7d0e2f63c63848bfab6e87cc974d06`
  （逐文件 Git blob SHA-1、SHA-256、字节数见
  `docs/data/linux-v6.12-sched.manifest.json` 与任务清单）。
- 边界：七文件小切片不是可编译内核，切片外头文件/类型缺失；仅 L1
  tree-sitter heuristic 索引，`coverage.by_origin=[]`、`active_origin=null`、
  `uncovered_snapshot_files=7`，**无 SCIP/L2 origin**。全文搜索命中、候选列表
  和 L1 启发式 refs 均不等同于完整语义引用/定义证明。
- 运行脚本通过 `--fetch` 从 raw.githubusercontent.com 按固定 commit 下载上述
  7 个文件，或通过 `--corpus DIR` 使用本地已有同 blob 切片；两者都强制校验
  每个文件的字节数、SHA-256 与 Git blob SHA-1 完全匹配公开 manifest。
- 脚本把已验证的真实 blob 写入临时本地 Git capture repo（固定 author/date，
  得到确定性 capture commit `c4186e6782754be78eb2055f7e91e3444a6a2b22`），
  任务真值由 `git show <captureCommit>:<path>` 原始行/字节独立重算。**不得从
  待测 UI 输出反推真值**；源文件内容仅作为普通数据读取，不执行其中任何看似
  指令的文本。

## 产物与运行环境（本次归档）

- 机器可读结果：`docs/data/web-reading-linux-v6.12-8dfdec5.results.json`
  （schema `openxref-web-reading-benchmark-v1`，290,394 B）
- 冻结任务/真值清单：`tools/real-project-web-reading.tasks.json`
  （schema `openxref-web-reading-tasks-v1`）
- Benchmark：`tools/bench-web-reading.mjs`（Node ESM + Playwright）
- 报告验证器：`tools/verify_web_reading_report.py`；回归/负控测试：
  `tools/test_bench_web_reading.py`
- 本次归档二进制：`xref` commit
  `8dfdec541ea0c9253ab2827664d664786cb89afd`（`dirty=false`，version `0.1.0`，
  index format `22`；运行前已校验 clean build-info）
- 浏览器/环境：Chromium **159.0.8154.108**（`channel=chrome`,
  headless），Node `v24.14.1`，`win32 10.0.26300 x64`；
  viewport 1280×720；真实 `xref serve --snapshot` 固定 pin
  `gen-1798173817068`；1 个丢弃 warmup pass + 3 个 measured warm repeats；
  每次重复新建浏览器 context 并重新加载 base page。
- 捕获/索引：`xref index` 在临时 capture repo 上索引 7 个真实文件，固定 pin
  加载；索引完成后才在临时 worktree 末尾追加 `DIRTY_LIVE_ONLY_WEB_BENCH_61c2`
  并新增未跟踪 `kernel/sched/dirty_live_only_web_bench.c`，用于 dirty 排除
  负控（**不改写上游/捕获 blob**，不触碰用户源码/索引）。

## 冻结 6 个真实阅读任务

任务真值和期望结果全部来自原始 `git show` blob 字节与实际源码上下文（行/
UTF-16 列/字节范围/符号上下文/引用调用点/预览窗口/coverage 期望），如下：

| 任务 id | 冻结阅读任务 | 结果 | 3 次 warm wall-clock min / median / max（ms） | 动作数（click/key/text/scroll=总计，waits） | 首次 repeat HTTP 请求/字节（initial；task operations） |
|---|---|---|---|---:|---|
| `search_definition_read` | 搜索 `sugov_update_single_freq` → 打开 cpufreq_schedutil.c:391 读取源码与 L1 xref | `success` / `success` | 155.846 / 161.157 / 170.930 | 1 / 1 / 1 / 0 = 3（waits 7） | init 6 req / 3 API / 942199 B / 13102 API B；ops 6 req / 6 API / 471007 B / 471007 API B |
| `long_file_outline_find` | 打开 13684 行 fair.c → 展开 563 项真实 Outline → 整文件 Find `update_load_avg` truncated 20 → 选第 20 条加载 6085 行窗口并验证真实可见高亮 | `success` / `success` | 410.999 / 441.862 / 456.543 | 4 / 2 / 2 / 1 = 9（waits 10） | init 6 req / 3 API / 942199 B / 13102 API B；ops 12 req / 12 API / 1487908 B / 1487908 API B |
| `ambiguous_candidate_selection` | 搜索 `update_load_avg` 调用点 → 观察 L1 ambiguous 2 候选、不自动选择 → 显式选择 `fair.c:4824:20` | `partial` / `partial_ambiguous_l1` | 432.675 / 438.677 / 440.660 | 2 / 1 / 1 / 0 = 4（waits 7） | init 6 req / 3 API / 942199 B / 13102 API B；ops 10 req / 10 API / 3131564 B / 3131564 API B |
| `refs_preview_and_return` | 打开 `detach_task` 定义 → L1 refs 2 条 → 固定 pin Preview 不改变主编辑器/URL → 关闭 → 点击引用 → Back 返回 | `success` / `success` | 361.251 / 378.205 / 389.950 | 4 / 1 / 1 / 0 = 6（waits 12） | init 6 req / 3 API / 942199 B / 13102 API B；ops 14 req / 14 API / 1439978 B / 1439978 API B |
| `permalink_new_page` | 复制固定 pin permalink（fair.c:9456）→ 新页面复现同一文件行与源码 | `success` / `success` | 427.279 / 457.839 / 469.705 | 2 / 1 / 1 / 0 = 4（waits 9） | init 6 req / 3 API / 942199 B / 13102 API B；ops 19 req / 16 API / 2381953 B / 1452856 API B |
| `negative_controls` | L1-only 覆盖、no-hit 字面查找、wrong pin 零数据请求、dirty worktree 排除、declaration-only L1 缺口 | `success` / `negative_controls_verified` | 1030.871 / 1044.834 / 1088.566 | 2 / 4 / 4 / 0 = 10（waits 15） | init 6 req / 3 API / 942199 B / 13102 API B；ops 35 req / 23 API / 7493769 B / 4739695 API B |

- 预期 `partial` 任务为 `ambiguous_candidate_selection`：真实 Linux `fair.c`
  的 `update_load_avg` 调用点有 `#ifdef CONFIG_SMP` 与非 SMP 两个条件定义
  （`fair.c:5235` / `fair.c:4824`），UI 显示 `AMBIGUOUS` 两候选且不自动选择；
  任务显式点击 `fair.c:4824:20` 并记录 `partial_ambiguous_l1`，不冒充完整
  唯一定义。
- `long_file_outline_find` 在真实 13684 行 `fair.c` 上展开 563 项 L1 Outline，
  整文件字面查找 `update_load_avg` 返回真实 `truncated`（前 20 条、
  `matches_seen=21`），点击第 20 条加载 `lines 5885–6884 of 13684` 目标窗口
  并验证 `.file-find-match` 实际位于可见 editor/scroller 裁剪区内（
  `elementFromPoint` 命中高亮、可见源码 ≥5 行），不以 `.toHaveText` 代替可见性。
- `refs_preview_and_return` 验证固定 pin 预览窗口（`fair.c` 9479–9483 原始行
  文本、reference-start 标记）不改变主编辑器/URL/history，关闭后点击 L1 引用
  定位到 `9481:3`，Back 恢复 `9456:13`。
- `negative_controls` 实际观察并记录：浏览器响应事件的 coverage 为
  `l2_covered=0`/`uncovered_snapshot_files=7`/`active_origin=null`/`by_origin=[]`；
  全文字面查找 no-hit 为 `complete` 空（明确 no-hit）；wrong-pin deep link 显示
  `.snapshot-unavailable` 且 `/file`、`/file/find`、`/xref`、`/refs`、
  `/xref/spans`、`/file/symbols` 零请求、URL 不改写；dirty worktree 的搜索/
  文件查找/未跟踪路径均不可见（固定 pin 仍为上游 blob）；`__update_load_avg_se`
  调用点只解析到 `pelt.h:5:5` declaration、无 definition（明确
  `partial_declaration_only_l1`，不虚构定义）。

## 计时、动作数与 HTTP 字节口径

- **计时**：每个 measured repeat 为每个任务新建 Chromium context，先加载
  base page，再只对“base 就绪后的任务操作”计 wall-clock `task_ms`；
  `initial_load_ms` 单独记录；`warmup` 流程丢弃不计入 measured。报告给出每个
  任务的 3 个原始样本及 min/median/max、每个 repeat 的跨任务总 `task_ms`
  与含初始加载总时间 min/median/max。延迟包含真实浏览器事件等待与本地
  loopback 传输，**仅作环境诊断基线，不是生产 SLO、不是人类任务测时、也
  不是完整无障碍合规审计**；本票未做可选的鼠标/纯键盘同任务对照。
- **动作数**：报告 `clicks` / `key_presses` / `text_inputs` / `scrolls` 及
  `total_actions`（四者之和）、显式条件等待 `waits` 与 `waited_ms`；不把
  Playwright 内部自动等待计为用户动作。任务均由真实可见 DOM/坐标/焦点/URL
  自然路径操作（搜索输入、搜索结果点击、Outline、Find、xref 候选/Preview、
  Copy permalink 实际剪贴板读回/新页面复现），不注入生产状态、不用直接 API
  替代 UI 操作（仅用 `/api/v1/health` 等待 server ready）。
- **HTTP 请求/响应字节与失败语义**：`BrowserMeter` 在真实 Playwright context
  的 `request` 事件（请求发起时）登记 request identity 并归属当前 phase（不在
  `response` 时才用可能已切换的 bucket）；`response` 只补 status 与
  `response.body()` 的真实 decoded 字节。每个 exchange 固定含 method/path/
  status/bytes/api/failed/failure/body_available/body_unavailable_reason/error：
  正常有 body 响应 `body_available=true` 记录实际 bytes；`requestfailed`（如
  连接中断）记 `failed=true, status=null, bytes=null, body_available=false,
  body_unavailable_reason=request_failed`；已收到 response 但 `response.body()`
  读取失败/截断记 `failed=true, bytes=null, body_available=false,
  body_unavailable_reason=body_read_error`（失败字节绝不伪作已知 0）；
  204/205/304/HEAD/1xx 等真实无 body 正常响应显式记 `failed=false,
  body_available=false, bytes=0, body_unavailable_reason=no_body_status_<code>
  / head_request_no_body`（本归档中 W6 页面资产 304 即此类，单 repeat
  `no_body_requests=3`）。
  `api_requests`/`requests` 按请求发起计数（含失败或 body 不可用的请求，不再等于
  “成功取得 body 的响应数”）；出现任何未预期 `requestfailed` 或 body 读取失败
  时 benchmark 默认 fail-closed（typed `browser_request_failed`），`total_response_bytes`/
  `api_response_bytes` 在失败时也不会伪报已知总和（独立 BrowserMeter 测试中为
  `null`）。
- 报告单列 `initial_load`（base 页面 HTML/JS/CSS 与 bootstrap API，例如 6 req /
  3 API / 942,199 B / 13,102 API B）与 `task_operations`（任务期间所有 API 与
  第二页面请求），并分别累计 `requests`、`failed_requests`、`no_body_requests`、
  `bytes_unknown_requests`、`total_response_bytes`、`api_requests`、
  `api_response_bytes`。初始加载静态资产包含在 `total_response_bytes` 中，API
  字节另计，避免混淆。归档中所有 repeat `failed_requests=0`、
  `bytes_unknown_requests=0`。
- 报告校验器对每条 exchange 核对字段语义（拒绝未知/伪造 API 路径、异常 500、
  非白名单错误状态、非失败/失败的矛盾字段、伪造错误字符串）、逐任务核对必须存在
  的真实操作 API 路由及状态（W6 仅允许显式 dirty-file 404 负控并必须实际出现），
  并按 exchange 求和核对声明计数/字节，防止伪造或漏计。

## 可复跑命令

```bash
# 构建并确认 clean binary（需要 Node >=20、web npm ci、Playwright Chromium）
cd web && npm ci && npx playwright install chromium && npm run build && cd ..
cargo build --release --locked -p xref-cli
target/release/xref build-info   # dirty 必须为 false

# 运行真实公开工程 Web 阅读基准（--fetch 会按固定 commit/hash 下载 7 个公开文件）
node tools/bench-web-reading.mjs \
  --binary target/release/xref \
  --fetch \
  --web-dist web/dist \
  --repeats 3 --warmup 1 \
  --out /tmp/web-reading-new-report.json
# 也支持离线已有同 blob 切片: --corpus /path/to/linux-v6.12-sched-slice

# 校验报告（缺失/额外任务、错 pin、错证据、计数不一致等都会非零拒绝）
python3 tools/verify_web_reading_report.py --report /tmp/web-reading-new-report.json

# 本地回归 + 报告验证器负控测试
python3 tools/test_bench_web_reading.py -v
```

输出边界：`bench-web-reading.mjs --out` 只允许写入**新的**报告目标（`open` 的
`wx` 语义，目标已存在即拒绝）或 `-`/stdout；不覆盖源码、索引或已有文件；
临时 capture repo/index/browser profile 只位于系统临时目录并在 finally 清理。
验证器只读报告/清单，不写任何输入。

## 验证器与负控

- `tools/verify_web_reading_report.py` 校验：任务集合与冻结清单精确一致（缺任务/
  多任务/重复/顺序变化拒绝）；每任务 truth 与冻结清单逐字段相等；每 repeat 的
  expected status/classification 与 `partial` 部分证据匹配；DOM/源码/坐标/
  Preview/permalink/wrong-pin/dirty/coverage 证据逐项对拍；W5 从实际
  `clipboard_url` 与 `new_page_url` 解析 loopback URL/query，逐项对拍 pin/path/
  line/char 及注释 params（不是只查前缀）；所有 `observed` pin 与报告 index pin
  相同；HTTP exchange 字段语义、任务必需操作 API 路由/状态、逐 exchange 求和与
  请求/字节计数一致；动作合计、timing 原始样本与 min/median/max、跨 repeat
  聚合、summary 计数一致；clean build-info、pinned corpus hashes、dirty capture
  标记和限制声明完整。
- `tools/test_bench_web_reading.py` 共 **27 tests**：真实归档通过验证器
  （6 tasks / 18 checked repeats / 5 success + 1 partial），并显式注入缺失任务、
  额外/重复任务、wrong pin、W1/W2 证据篡改、伪造 partial 为 success、task truth
  篡改、HTTP 请求/字节计数不一致、伪造操作 API 路径 `/api/v1/not-a-real-endpoint`
  + 500 + error、已知错路由替代必需 `/api/v1/search`、异常 500 成功、failed
  exchange、initial-load 未知 endpoint/error、304 资产错误 bytes/reason、动作
  计数不一致、timing 聚合/sample 不一致、repeat 总时间不一致、dirty binary、
  corpus hash 篡改、伪造失败/ok=false、W5 实际 clipboard/new-page URL 与注释
  params 不一致等负控确认全部拒绝；另有 benchmark CLI 既有输出拒绝覆盖（保留
  原内容）与非法 `--repeats` 参数测试，以及 `tools/test_browser_meter.mjs`
  真实 Chromium 三端点+204 负控（`/good` 200 5B、`/api/v1/aborted` socket close
  无 response、`/api/v1/truncated` 200 Content-Length 100 仅 3B 后断开、
  `/api/v1/204`：5 requests / 2 failed / 1 no-body / api_requests 4，失败
  bytes=null、totals=null，默认 meter fail-closed）。CI package job 已加入该测试
  步骤（此前步骤安装了 Playwright Chromium；本地无 bundled browser 时回退本机
  Chrome channel，测试本身不访问外网）。

## 限制

- 七文件真实 Linux 切片、单一 L1 heuristic 索引；没有 SCIP/L2 origin，不能
  把文本命中、候选或 L1 refs 当作完整语义准确率/引用全集；`ambiguous` 与
  declaration-only L1 缺口已显式记录而非补齐。
- 只是 6 个冻结阅读任务的可复现基线，不是全站/全仓库 benchmark、不是并发
  混合负载、不测冷缓存/资源峰值/网络故障注入，也不是生产 SLO。
- 本机 Windows 本地 Chromium 159 运行结果；换 binary 构建、extractor、索引
  format、OS/browser 版本或语料 commit 后需重新生成报告。报告中的 pin 是本次
  临时索引身份，不是跨运行固定值。
