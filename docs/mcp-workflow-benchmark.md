# 本地 MCP 阅读与 refs 续页可复现测量（#76）

Harness：`tools/bench-mcp-workflow.py`，测试：`tools/test_bench_mcp_workflow.py`。
本次只交付一个可重复运行的本地测量脚本和说明，不改 MCP/HTTP 功能。它验证的是
**固定快照上真实 `xref serve` + 真实 `xref mcp` 的本地阅读工作流可复现性**，
不是 LLM 调用、公网仓库、速度优化、实仓推广或生产 SLO 结论。

## 固定夹具（独立期望来自生成器）

生成器 `build_fixture_files()` 每次在临时目录写出完全相同的 LF-only C 夹具：

- 8 个文件，固定 digest（本次运行）
  `767d54c8cb04a91230b4838e641840351fa5ba7eefde5a43723816f3bbb67dc1`。
- 已知目标符号 `bench_target`：`src/bench_target.c` 中唯一定义
  （0-based line 2 / UTF-16 char 4），声明在 `include/target_api.h`。
- 11 条准确引用分布在 5 个不同路径：
  `src/callers/caller_01.c` 3 条、`caller_02.c` 2 条、`caller_03.c` 3 条、
  `caller_04.c` 1 条、`caller_05.c` 2 条。`--page-limit 3` 下固定为 **4 页**，
  page sizes `[3, 3, 3, 2]`。
- 明确非命中对照：`src/no_hit.c` 中 `unrelated_control`（定义位于 line 2 /
  char 4），既不是目标 symbol id，也没有任何引用；目标 refs 页不得包含其路径。
- 独立期望由生成器直接扫描自己写出的源文件得到：每条期望引用记录
  `path`、`start_byte`、`end_byte`、0-based UTF-16 `start_line`/
  `start_character`/`end_line`/`end_character`，按 `(path 字节序, start_byte,
  end_byte)` 排序并检查无重复。**不是**以“MCP 与 HTTP 相同”代替正确性；HTTP
  一致性是额外的字段对照检查。

## 实际工作流与校验

1. `xref index` 构建真实索引；`xref serve -i <index> -r <fixture> --bind 127.0.0.1`
   启动本地后端；`xref mcp --backend <url>` 启动真实 stdio 适配器子进程。
2. 脚本自身是真实 newline-delimited JSON-RPC 2.0 客户端：`initialize`、
   `notifications/initialized`、`tools/list`（确认当前工具清单包含既有七个
   工具 `openxref_workspace`/`openxref_file`/`openxref_xref`/`openxref_refs`/
   `openxref_relationships`/`openxref_context`/`openxref_search`，并随
   #132/#133/#135/#163/#165/#167/#170/#174/#176/#178/#245/#247/#249 增加至当前二十工具（含
   `openxref_file_history`/`openxref_file_diff`/`openxref_directory_history`/
   `openxref_file_history_pages`/`openxref_directory_history_pages`/
   `openxref_search_ast`/`openxref_include`/`openxref_file_symbols`）；
   不改变本工作流任务本身），随后在同一 pin 上执行
   `openxref_file → openxref_xref → openxref_refs`。
3. `openxref_xref` 从目标定义解析出 `refs_for`（不透明 `symbol_id`）。refs
   逐页请求时，下一页**原样发送上一页服务端返回的 `next_cursor` 字符串**，
   不自行计算 offset、不重建/修改游标、不自动 re-pin、不做隐藏重试。
4. 每一页 refs 都做：
   - 独立生成器期望校验：本页及累计 refs 的路径/字节范围/UTF-16 行列/顺序/
     无重复，总条数 11；页数/页大小/最后一页 `complete=true`、
     `next_cursor=null`、`next_offset=null`；非尾页 `complete=false`、
     `next_cursor` 非空且仅首页保留 legacy `next_offset=limit`；
   - HTTP 字段对照：同 pin 同参数直接 `GET /api/v1/refs` 响应对象与 MCP
     `structuredContent.response` 精确相等；校验 #65 透传的
     `limits.complete` / `limits.truncated` / `limits.returned_references` /
     `limits.next_cursor` / `limits.next_offset` / `limits.evidence_complete` /
     `limits.evidence_budget_reached` / `limits.partial_reason`，以及响应和逐条
     reference 的 `evidence_complete`、`evidence_budget_reached`、
     `evidence_partial`、`partial_reason`（本夹具应为 evidence complete、无
     budget partial；任何不完整/未完成结果都会报错而不是成功）。
   - `openxref_file` 的独立行窗口/行数/内容来自生成器，`openxref_xref` 的
     resolved/唯一定义路径与范围来自生成器；两者也逐字段对照同 pin HTTP。
5. 负控：
   - 固定错 pin `gen-wrong-pin-negative-control` 对三个工具各调用一次：必须
     `isError=true`、typed `code=snapshot_mismatch`、`retryable=false`、
     `_meta.http_status=409`、带 `re-pin` hint、**不包含 `response` 数据**，
     且与直接 HTTP 409 响应体相等；只尝试 1 次，不重试、不回退当前代。
   - 跨代负控：复制夹具并增加一个 caller 文件生成第二个真实 generation，
     启动第二个真实 `xref serve`/`xref mcp`；断言新旧 pin 不同、新 pin 正控
     可读文件；再用旧 pin 调三个工具，全部同样被 typed 409 拒绝且无数据回落。
6. 失败语义：工具错误、HTTP/协议错误、超时（`--timeout`）、页数上限
   （`--max-pages`）、缺失字段、未完成 refs、验证器不匹配都会输出
   `ok=false`/`status="failed"` 并以非零退出；脚本在 `finally` 中终止所有
   server/MCP 子进程并删除临时夹具目录。服务启动等待全程使用同一个
   `time.monotonic()` 时钟，单次健康探测与 sleep 均受剩余预算约束，跨截止才
   ready 不算成功；`Server` 构造器任何异常路径（含非对象健康 JSON）都会
   停止子进程并关闭日志句柄；`--timeout`/`--repeats`/`--page-limit`/
   `--max-pages` 的 NaN/Infinity/非正值返回 `invalid_argument` 严格 JSON；
   `mcp_startup_ms` 从 spawn 前开始计时到 initialize 响应；子进程超时输出的
   bytes/str 统一经 `_as_text` 转成可 JSON 序列化文本，最终序列化失败降级为
   最小严格 JSON 错误报告（`report_serialization_failed`）；`write_output` 返回
   是否正常序列化并写出，降级序列化或 `--output`/stdout 写入失败（typed
   `report_serialization_failed`/`report_output_failed`）时 `main` 一律非零退出，
   不会内存 `ok=true` 却以 0 退出或裸 Traceback。

## 命令

```bash
# 完整验收运行（默认 --repeats 5 --page-limit 3 --max-pages 20 --timeout 30）
python3 tools/bench-mcp-workflow.py \
  --binary target/release/xref \
  --repeats 5 --page-limit 3 --max-pages 20 --timeout 30 \
  --output /tmp/mcp-workflow.json

# 测试（含生成器确定性、验证器“故意少一条期望引用”负控、真实 binary smoke）
XREF_BIN=/path/to/xref python3 tools/test_bench_mcp_workflow.py -v
```

本地 Windows 验收使用 `target/debug/xref.exe`；CI `package` job 增加
`XREF_BIN="$PWD/target/release/xref" python3 tools/test_bench_mcp_workflow.py -v`。

## 机器可读 JSON 字段定义

报告输出口径（fail-closed）：**stdout 是主报告通道**。即使 `--output` 已成功
写出完整成功报告，只要 stdout 写入失败即视为报告未送达，`write_output` 返回
False 且 `main` 以非零退出（最小 `report_output_failed` 严格 JSON 会尝试写到
stderr）。若 `--output` 写入失败，stdout 会被替换为最小
`report_output_failed` 严格 JSON 错误报告，`main` 以非零退出；此时目标
`--output` 文件可能不存在、不完整或保留旧内容，不能视为有效成功报告。调用方
不应在看到非零退出码时依赖 `--output` 中的内容。

单次 stdout 输出（同时可 `--output` 写文件）包含：

- `schema`、`ok`、`status`、`error`（失败时含 `code`/`message`）。
- `fixture`：`fixture_id`、`generator_version`、文件列表/字节数/digest、
  目标定义、`expected_refs` 与计数、`non_hit` 控制。
- `binary`：解析后路径、sha256、大小、`xref build-info` 的 version/commit/dirty/
  index_format、脚本运行时的 git HEAD。
- `pin`/`pins`：`CURRENT` 固定 pin，以及 `/api/v1/health` 和 `/api/v1/stats`
  返回的同一 `snapshot_id`。
- `workflow.observed`：每轮 `returned_items`（file 行数、xref targets 数、
  refs 条数）、`pages_per_repeat`、`page_sizes_per_repeat`、`tool_calls_per_repeat`
  及总数、各轮验证/HTTP 对照是否通过。
- `protocol_reply_bytes`（每次重复及聚合原始值）：每轮工作流所有 `tools/call`
  的 xref mcp stdout 原始 JSON-RPC 响应行 UTF-8 字节总长，**包含**行尾换行符
  与完整 JSON-RPC/MCP 信封、`content`、`structuredContent` 元数据；不含
  `initialize`/`tools/list`、preflight、非命中/负控调用。
- `effective_data_bytes`（每次重复及聚合原始值）：每轮所有 `tools/call` 的
  `structuredContent.response`（v1 file/xref/refs 数据载荷）按
  `ensure_ascii=False, sort_keys=True, separators=(",",":")` 重新序列化后的
  UTF-8 字节总和；不含 JSON-RPC/MCP 信封，且因重新序列化可能与线上空白/键序
  不同。每轮 `bytes_breakdown` 给出按工具/按 refs 页拆分。
- `one_time` 与计时定义：
  - `fixture_generation_ms`：Python 写夹具文件，不含子进程；
  - `index_build_ms`：启动 `xref index` 到退出的 wall，含一次性进程启动与建索引；
  - `server_startup_ms`：启动 `xref serve` 到首次 `/api/v1/health ready=true`，
    含进程启动与快照加载；
  - `mcp_startup_ms`：spawn `xref mcp` 之前开始计时，到收到 `initialize` 响应，
    含进程启动、stdout/stderr reader 线程建立与 initialize 往返；
    `mcp_discovery_ms` 为 `notifications/initialized` + `tools/list`；
  - `samples[].workflow_ms`：一轮中 `openxref_file` + `openxref_xref` + 所有
    `openxref_refs` 页的 JSON-RPC 单次写/读往返 wall 之和，**不含**启动、
    initialize、preflight、验证和直接 HTTP 对照；
  - `validation_http_ms`：每轮直接 HTTP 字段对拍耗时，单独报告；
    `elapsed_including_validation_ms`：整轮包含验证的 wall。
- `workflow.aggregate`：固定重复次数的原始样本数组及 min/median/max 描述性
  分布；不把单机延迟当 SLO。
- `non_hit_control`、`negative_controls.wrong_pin`、
  `negative_controls.cross_generation` 的逐项检查结果。
- `limitations`：合成夹具、本地暖读、无 LLM/公网/远程 transport/批次续页、
  不测冷缓存、不测并发负载/SLO。

缓存口径：server 与 MCP 进程启动并初始化后，在同一暖会话上重复；**不主动
清 OS page cache 或内部缓存，不测也不宣称冷缓存结果**。

## 验收运行记录（2026-12-21，共享基准主机，环境详情已脱敏）

命令：

```powershell
python tools/bench-mcp-workflow.py --binary target/debug/xref.exe `
  --repeats 5 --page-limit 3 --max-pages 20 --timeout 30 `
  --output docs/data/mcp-workflow-8e12a9d.results.json
```

结果归档：`docs/data/mcp-workflow-8e12a9d.results.json`（`ok=true`,
`status="success"`）。

- Binary：commit `8e12a9dec07efb91766ca106a37982ba2c5d524f`（`dirty=false`，
  version `0.1.0`，index format 22），sha256
  `bf26914a07741cb82e37b9cbc5c3c6c4cee3d2c7dc7f08a04a5c3d80b47ea4f3`。
- Fixture：`mcp-workflow-fixture-v1`，8 文件，digest
  `767d54c8cb04a91230b4838e641840351fa5ba7eefde5a43723816f3bbb67dc1`，
  独立期望 11 refs / 5 路径 / 4 页 `[3,3,3,2]`。
- Pin：`gen-1797851020271`（`CURRENT` = health = stats；跨代新 pin
  `gen-1797851022195`）。
- 5 轮重复，每轮：返回 11 refs、4 refs 页、6 次 tool call
  （1 file + 1 xref + 4 refs）；每轮 file 6 行、xref 1 target；5 轮合计 30 次
  tool call、55 条 refs 返回；所有轮独立 oracle 与 HTTP 字段对拍通过。
- 字节（每轮原始样本）：`protocol_reply_bytes` = `[31412, 31414, 31414,
  31414, 31414]`；`effective_data_bytes` = `[10824, 10824, 10824, 10824,
  10824]`。
- 暖读 `workflow_ms` 原始样本：`[15.237, 12.567, 13.210, 16.209, 36.813]`
  （min/median/max `12.567 / 15.237 / 36.813 ms`，含一次系统调度长尾样本，
  原样保留）；`openxref_file` 原始样本
  `[1.554, 1.253, 1.446, 1.566, 1.754]`；`openxref_xref` 原始样本
  `[2.047, 1.939, 1.968, 1.969, 2.229]`；`openxref_refs` 各页共 20 个原始样本
  min/median/max `2.056 / 2.795 / 24.595 ms`。这些只是该机器该夹具的暖读 wall
  样本，不是 SLO。
- 一次性开销：夹具生成 `6.801 ms`，`xref index` `259.851 ms`（含进程启动），
  `xref serve` 启动到 ready `562.000 ms`，`xref mcp` spawn 前到 initialize
  `70.703 ms`，discovery `0.364 ms`，整脚本 wall `3308.258 ms`。
- 控制：非命中对照通过（`unrelated_control` 0 refs，complete 无 cursor）；
  固定错 pin 三工具 typed 409、1 次尝试、无 response/无回退且直接 HTTP 409
  一致；跨代旧 pin 三工具同样 typed 409 无回退，新 pin 正控通过。
- 测试：`XREF_BIN=target/debug/xref.exe python tools/test_bench_mcp_workflow.py -v`
  → 14 tests OK：原有 12 项（生成器确定性/独立期望、验证器负控、真实 binary smoke
  + `--max-pages 2` 失败、4 项 Server 失败清理/严格数值参数、4 项超时/序列化兜底）
  继续通过，新增 2 项：`test_main_subprocess_exit_nonzero_when_success_report_serialization_falls_back`
  （经 `main` 子进程：内存 `ok=true` 但报告含 bytes 不可序列化 → rc≠0，stdout 与
  `--output` 都是严格 JSON `report_serialization_failed`，无 Traceback）与
  `test_write_output_io_failures_are_typed_nonzero_without_traceback`（`--output`
  指向目录或 stdout 写入失败 → typed `report_output_failed`、`write_output`
  返回 False、`main` 非零退出且不抛裸异常）。

## 未覆盖/限制

- 单机 Windows 本地合成夹具、固定 5 轮暖读；未做冷缓存、并发/负载、长时间
  运行、macOS/Linux 实跑记录（CI package job 会在 Linux 上用 release binary
  跑同一测试 smoke）。
- 不测 LLM 调用、真实大仓、公网服务、远程 MCP transport、RPC 批次续页；
  不改 MCP/HTTP 功能，不将本结果外推为生产性能结论。
