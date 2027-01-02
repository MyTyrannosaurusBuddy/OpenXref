# 官方 MCP Python SDK 客户端互操作验收（#138）

本验收仅使用固定版本的官方 MCP Python SDK（`mcp==1.27.0`）的
`mcp.client.stdio.stdio_client` + `mcp.ClientSession`（真实 stdio 子进程协议），
连接真实 `xref mcp` 子进程与固定 loopback `xref serve`；不使用自写 JSON-RPC
客户端，不改服务端、工具契约或 transport。

## 固定依赖

- 依赖锁文件：`tools/mcp-sdk-requirements.txt`（`mcp==1.27.0` 及安装时全部传递
  依赖精确版本，含 `pyjwt[crypto]` 带入的 `cryptography==51.0.1`、
  `cffi==2.1.1`、`pycparser==3.12`；`pywin32` 仅 Windows 启用）。
- 可复现安装：
  ```pwsh
  python -m pip install -r tools/mcp-sdk-requirements.txt
  ```
- 运行前脚本会检查 `mcp` 发行版版本必须为 `1.27.0`，且锁文件中适用于当前平台
  的每个依赖版本都精确匹配；不匹配以 typed 错误非零失败，不会用替代协议客户端
  冒充 SDK。

## 运行

```pwsh
python tools/verify_mcp_sdk_interop.py --binary target/release/xref.exe `
  --timeout 60 --overall-timeout 900
```

脚本仅向 stdout 输出一个 JSON 报告（`schema=openxref-mcp-sdk-interop-v1`）；
通过退出码 0，任何失败退出码非 0 且带 `error.code/message`。整体 deadline 会
传递剩余预算到每个同步子进程/HTTP 调用和 SDK await，并在每个同步阶段前后
拒绝后续阶段，超时不会继续推进 fixture、server 或后续检查；清理使用独立有界
预算（`cleanup_timeout_s`、单独记录 `cleanup_ms`）且只在工作流 deadline 之外
执行。SDK 子进程关闭、`xref serve` 停止、代理停止和临时目录移除均记录实际
结果；任一清理失败或无错误地失败时以 typed `cleanup_failed`（或原错误）非零
退出，不会报告 `ok=true`。只访问合成临时 fixture 与 loopback，不调用付费模型、
外部服务、私有代码或用户开发端。

## 覆盖内容

- 真实 Git A/B 两代提交与公开合成 C 语料（45 个调用 + 目标定义/头文件 + 注入
  文本文件 + 5200 行 `src/long.txt` + overlap/CRLF/裸 CR/emoji/Unicode/NFC/
  NFD 路径与字面 `%+`/空格文件）；两 origin（A/B）最小手工 protobuf SCIP 关系
  fixture，另在 `src/partial.c` 的同一 range 注入 512 个不同 SCIP noise
  occurrence 触发既有 refs evidence budget partial（不修改 fixture 以外的任何
  行为）。
- 官方 SDK `initialize()` 协议协商记录（SDK 1.27.0 请求 `2025-11-25`，现有
  adapter 按既有契约回退 `2024-11-05`，两者均记录）、`tools/list` 二十九工具
  按固定 discovery 顺序精确列表（#316 新增 `openxref_search_literal`，#320 新增 `openxref_symbols_prefix_pages`；当前末尾为 `openxref_mount_file_diff`、
  `openxref_mount_file_history`、`openxref_mount_file_blame`；A/B 两次真实
  发现均严格等序且拒绝重复/缺失/额外/重排，重排即失败）、
  annotations/inputSchema（含 workspace mode、context 八分支（#264 新增
  `search` required string `q` + optional strict integer `limit` 1..=200
  default 100，无 item 级 `snapshot_id`/`root`/`offset`/`cursor`；#312 为该
  search 分支新增 optional omitted-only literal string `mount`
  `{"type":"string"}` 无 minLength/maxLength，仍 required `["kind","q"]`、
  `additionalProperties=false`、八 kind/27 tools 原顺序不变，描述明示
  scoped 九字段/旧 unscoped 八字段按请求 index/kind/pin/mount 绑定、
  local 400 零 POST、item-local errors siblings 与单 POST 不自动续页；#269 refs
  branch 新增 optional string `cursor` 并以 `allOf` condition 在缺 `exact_path`
  的 legacy 分支禁止任何 present cursor，description 明示 cursor 仅 exact_path
  合法/无自动续页/raw parser 对非法类型保留 HTTP item-local typed 错误而 SDK
  schema 仅声明合法 string，legacy 分支 no cursor；#274 第六分支
  `symbol_location` required signed i64 JSON integer `symbol_id`、exact i64
  minimum/maximum、仅 kind/symbol_id 两属性、`additionalProperties=false`、
  无 item 级 `snapshot_id`/`root`/`path`/`origin`/`offset`/`cursor`，描述明示
  本地结构 400 零请求、合法 i64 原值转发不 clamp/字符串化/舍入、item-local
  errors/siblings/budgets/结果由 HTTP 权威；#306 第七分支 relationship_neighborhood required signed i64 JSON integer symbol_id（exact i64 bounds，含 <=0 结构合法转发 HTTP item-local）、raw string origin/direction、optional omitted-only strict unsigned integer depth/max_nodes/max_edges/max_output_bytes（schema minimum 0/maximum 18446744073709551615/default 1/64/100/262144，业务非法值交给 HTTP item-local 保留 sibling；结构 null/负/浮点/越 wire/未知字段本地 400 零请求）、additionalProperties=false、无 item 级 pin/root/cursor；#308 第八分支 symbol_details required signed i64 JSON integer symbol_id（exact i64 bounds，含 <=0 结构合法转发 HTTP item-local）、optional omitted-only strict unsigned integer location_limit/max_output_bytes/max_source_read_bytes（schema minimum 0/maximum 18446744073709551615/default 20/262144/8388608，业务范围/默认由 HTTP 实现，0/>max 交给 HTTP item-local 保留 sibling，结构 null/负/浮点/越 wire/未知字段本地 400 零请求）、additionalProperties=false、无 item 级 pin/root/path/origin/cursor）、limit 边界、
  `openxref_symbols_qualified` required/container/name 边界、`openxref_file_find`
  required path/needle 与 limit 1..=200 边界、`openxref_file_blame` required
  snapshot_id/path/start_line/end_line 与 path maxLength 4096/1-based minimum 1
  边界、`openxref_file_history` required snapshot_id/path 与 limit 1..=100
  default 20 边界、`openxref_file_diff` required
  `old_snapshot_id`/`new_snapshot_id`/`path`、path maxLength 4096 且无单
  `snapshot_id`/预算字段边界、`openxref_directory_history` required `snapshot_id`/`path`（均 minLength 1，path maxLength 4096；无 repo/root/commit/revision/limit/cursor/page_token/预算属性）、
  `openxref_file_history_pages` 与 `openxref_directory_history_pages` 两支
  `oneOf` 均 `additionalProperties=false`（首次 required `snapshot_id`/`path`
  + 可选 page_size 1..=100 default 20；续页仅 required `page_token` minLength 1；
  顶层属性并集四字段且无预算/cursor/root 字段；仅这两个单次消费分页工具
  `idempotentHint=false`，其余 27 个工具保持 `idempotentHint=true`；#245 新增只读 `openxref_search_ast` 的 closed schema（required snapshot_id/q、optional limit 1..=500 default 500、optional opaque cursor）保持 `idempotentHint=true`；#316 新增只读 `openxref_search_literal` 的 closed schema（required raw non-empty snapshot_id / raw string q、optional omitted-only strict integer limit 1..=200 default 100、optional omitted-only raw string cursor；`structuredContent` 直接等于 #315 闭集 14 字段无 wrapper，text JSON 相等）保持 `idempotentHint=true`；#320 新增只读 `openxref_symbols_prefix_pages` 的 closed schema（required snapshot_id/prefix、optional omitted-only strict integer limit 1..=100 default 20、optional omitted-only non-empty ASCII opaque cursor <=4096 bytes；`structuredContent` 直接等于 #319 闭集 9 字段无 wrapper，text JSON 相等）保持 `idempotentHint=true`；#247 新增只读 `openxref_include` 的 closed schema（required snapshot_id/path/target、optional integer line 0..=4294967295、optional boolean quoted default false，无 path/target minLength/maxLength）保持 `idempotentHint=true`；#249 新增只读 `openxref_file_symbols` 的 closed schema（required snapshot_id/path、optional strict u64 limit 0..=18446744073709551615 default 500、independent boolean include_variables/include_fields default false，closed #213 4/9 fields）保持 `idempotentHint=true`；#251 新增只读 `openxref_symbols_substring` 的 closed schema（required snapshot_id/substring、optional strict integer limit 1..=100 default 20）保持 `idempotentHint=true`；#253 新增只读 `openxref_files_basename` 的 closed schema（required snapshot_id/basename、optional strict exact 64-bit integer limit 1..=100 default 20，保留重复/非规范化 opaque path 与重复相同四字段投影）保持 `idempotentHint=true`；#289 新增只读 `openxref_symbol_details` 的 closed schema（required snapshot_id/signed i64 symbol_id、optional strict exact 64-bit integer location_limit 1..=100 default 20 / max_output_bytes 1..=262144 default 262144 / max_source_read_bytes 1..=67108864 default 8388608；`structuredContent` 直接等于 #286 闭集 24 字段，无 wrapper）保持 `idempotentHint=true`；#296 新增只读 `openxref_relationship_neighborhood` 的 closed schema（required raw non-empty snapshot_id / strict positive signed i64 symbol_id 1..=i64::MAX / raw origin / direction incoming|outgoing，optional strict integer depth 1..=2 default 1 / max_nodes 1..=64 default 64 / max_edges 1..=100 default 100 / max_output_bytes 1..=262144 default 262144；`structuredContent` 直接等于 #293 闭集 13 字段，无 wrapper）保持 `idempotentHint=true`；#298 新增只读 `openxref_mount_file_diff` 的 closed schema（required raw non-empty old_snapshot_id/new_snapshot_id + literal workspace path mount/repo-relative、optional strict integer max_output_bytes 1..=1048576 default 262144 / max_lines 1..=10000 default 2000 / timeout_ms 1..=30000 default 5000，context_lines 固定 3；`structuredContent` 直接等于 #292 闭集 26 字段，无 wrapper）保持 `idempotentHint=true`；#299 新增只读 `openxref_mount_file_blame` 的 closed schema（required raw non-empty snapshot_id + literal workspace path mount/repo-relative + strict positive 1-based closed integer start_line/end_line，fixed budgets max_lines=200/max_output_bytes=262144/timeout_ms=5000，无预算/root/repo/commit/revision 参数；`structuredContent` 直接等于 #283 闭集 19 字段，无 wrapper）保持 `idempotentHint=true`；#301 新增只读 `openxref_mount_file_history` 的 closed schema（required raw non-empty snapshot_id + literal workspace path mount/repo-relative，optional strict integers limit 1..=100 default 20 / max_commits_scanned 1..=4096 default 256 / max_output_bytes 1..=1048576 default 262144，无额外预算/root/repo/commit/revision/cursor 参数；`structuredContent` 直接等于 #262 闭集 18 字段，无 wrapper）保持 `idempotentHint=true`；#303 为既有 `openxref_files_basename` 扩展 optional literal string `mount`（closed schema 仅增 `mount: {"type":"string"}`、无 minLength/maxLength，仍 required snapshot_id/basename + optional limit，保持 `idempotentHint=true`；scoped 七字段/work 与 unscoped 五字段均经真实多 mount server 直连 HTTP 对拍）；#310 为既有 `openxref_search` 扩展 optional literal string `mount`（closed schema 仅增 `mount: {"type":"string"}`、无 minLength/maxLength，仍 required snapshot_id/q + optional limit/offset，保持 `idempotentHint=true`；scoped 九字段/evaluator-resolved mount 证据与 unscoped 八字段均经真实多 mount server 直连 HTTP 对拍）；#312 为既有 `openxref_context` 的 `kind=search` 分支扩展 optional omitted-only literal string `mount`（closed schema 仅增 `mount: {"type":"string"}`、无 minLength/maxLength，required 仍 `["kind","q"]`、可选 limit 1..=200 default 100，八 kind/27 tools 原顺序不变，保持 `idempotentHint=true`；真实多 mount server 上 scoped 九字段与旧 unscoped 八字段按请求 index/kind/pin/mount 绑定并经实际 HTTP POST body 与直连 POST/GET 对拍）），并计算
  schema digest。
- 最终 JSON 报告输出边界递归脱敏（只作用于打印副本，不改 MCP 响应或真实
  HTTP 请求）：嵌套 error `details`/`message`/`target`/`expected` 中的 raw
  `fhp1:`/`dhp1:` 及 percent-encoded `fhp1%3A`/`dhp1%3A` token 统一替换为
  `<redacted-page-token>`，同时保留 typed error code、计数、路径与 cleanup
  状态；失败路径与成功路径都保证输出零真实 token（真实 session 受控
  continuation target failure 负控参数化覆盖 file 与 directory 两种 token +
  正常 success 正控）。
- 显式固定 pin 流程：`openxref_workspace(mode=discover)` →
  `openxref_search` → `openxref_file` → `openxref_xref`（点查目标 symbol_id）→
  `openxref_refs`（`limit=20`，3 页 20/20/6，共 46 行，按独立源码 oracle 校验
  无重复/漏项，逐页对拍 fixed-pin HTTP；#148 增补一个官方 SDK `exact_path`
  正例：`src/callers.c` 单页 20 行、精确请求带 `exact_path` 且无 offset、
  `terminal/complete/evidence_complete/next_cursor` 与 fixed-pin HTTP 对拍）→
  `openxref_relationships`（真实 SCIP
  origin A 截断页 2 边 + all-origin 8 边，逐字段对拍 HTTP）→ `openxref_context`
  （14 items：file/xref/legacy refs/exact_path refs（`src/callers.c` limit=20，
  对拍同 pin 单 GET exact oracle、单 POST、无 hidden GET）/relationships(A/B)/
  #264 `search`（`q=target_fn`, `limit=5`，首屏与同 pin 直接
  `GET /api/v1/search` offset=0 逐字段对拍、同一单 POST、无隐式 GET 或自动
  续页）/6 个 #274 `symbol_location`（target located、注入 known
  no_readable_location 成功无 location、合法 <=0 bad_request、unknown/i64::MAX
  not_found、4097 行注入 hard_limit item-local symbol_location_limit_exceeded）
  /item-local 错误；整批 9 个成功 item data 逐项对拍固定 pin HTTP；
  #269 显式 v2 cursor continuation：用该批 exact_path refs 返回的
  `next_cursor` 在 `openxref_context` 内显式发第二页 `limit=5` + 合法 file
  与 #274 symbol_location sibling，恰一次 POST、对拍同 pin direct context/GET
  v2、返回 5 行且 `next_cursor` 前进、无反首屏/自动翻页；#274 额外 19 类本地
  结构错误（含 mixed exact_path raw token + malformed symbol_location、错 pin +
  local invalid）typed 400 zero request、合法 signed i64 0/-1/i64::MIN/
  i64::MAX/±(2^53±1) 与 located sibling 同批单 POST 原值转发及 item-local
  错误隔离/重复确定、错 pin 409 pin 优先/单 POST/无自动 retry）→
  `openxref_symbols_qualified`（#153 固定 pin + `QualifiedContainer`/
  `qualified_method` limit=1：单次 GET `/api/v1/symbols/name-qualified`，
  response/outcome/work 与同 pin direct HTTP 逐字段对拍，outcome=complete、
  entries=1、scan_budget=4096，text JSON == structuredContent；另在未启用
  `--symbol-name-qualified` 的 B 服务上以 B pin 调用验证 `409
  symbol_name_qualified_unavailable` 与错 pin 区分）→ `openxref_symbols_location`
  显式固定 pin 链（#155：qualified 返回的 `symbol_id` → 单 GET `/api/v1/symbols/
  location` 得 `located`/原始 `location`/完整 identity/status 并与直连 HTTP
  逐字段对拍，保留 raw role 与 1-based byte column，不伪 UTF-16 → 显式 pin
  的 `openxref_file` 读取该 location path 与 HTTP 对拍 → 显式 pin 的
  `openxref_refs` 用同一 symbol_id 与 HTTP 对拍；每步独立固定 pin、各恰一次
  GET、text JSON == structuredContent）→ `openxref_symbols_prefix` 显式选择
  链（#157：固定 pin `prefix="qualified_"` limit=10 单 GET `/api/v1/symbols/
  name-prefix`，对拍同 pin HTTP 的 5 字段与 identity-only entries，`requested/
  response` 保真且无 work/total/cursor/next_cursor/location；Python 侧按精确
  `name=="qualified_method"` 显式选择 `symbol_id`（不自动选第一条），再用该
  显式 ID 按固定 pin 调 `openxref_symbols_location`（located + raw
  location）→ 显式 pin `openxref_file`（location path）→ 显式 pin
  `openxref_refs`（selected ID），每步恰一次 GET 并与直连 HTTP 对拍；另对
  注入的 `mcp_location_` 前缀验证 container null 保留、identity-only 无
  location 字段，显式选择无可读位置的 `mcp_location_no_readable` 查 location
  返回 200 no_readable_location 且无 location，不伪造位置）→ `openxref_file_find`
  整文件字面查找（#163：固定 pin 下 10 个真实 Git A/B 正例覆盖 5200 行
  `long_needle` 默认20与 limit=2 K+1 truncated、overlap `aa`、CRLF/bare CR、
  emoji/Unicode、NFC/NFD 路径与字面 `%+` 精确一次编码；每例单 GET
  `/api/v1/file/find`、七字段 `response` 与直接 pinned HTTP 及独立 raw git-blob
  UTF-16/byte oracle 逐项对拍，`text` JSON == `structuredContent`）→
  `openxref_file_blame` 行归属（#165：A/B 固定 pin、多行跨 A/B commit oracle、
  `src/long.txt` 1..=200 行边界、NFC/NFD literal 路径单次编码、4096 字节
  ASCII/UTF-8 路径本地合法转发 404、缺失路径 404、合法 A pin 对 B 409 与
  错 pin + >200 行本地 400 零请求；每例与直接 HTTP 及真实 Git commit 归属
  对拍，完整 16 字段 response 保真，不制造 source/author/cursor 字段）→
  `openxref_file_history` 固定快照近期文件历史（#167：A/B 固定 pin、默认
  limit 与 1..=100 K/K+1 边界、NFC/NFD literal 路径单次编码、4096 字节
  ASCII/UTF-8 路径本地合法转发 404、缺失/冒号 literal 路径 404、合法 A pin
  对 B 409 与错 pin + limit 101 本地 400 零请求；每例与直接 HTTP 及独立 raw
  `git log/cat-file/show` oracle 对拍，完整 15 字段 response 与固定预算
  `max_commits_scanned=256`/`max_output_bytes=262144` 保真，无
  budget/repo/root/commit/revision/cursor 字段）→ `openxref_file_diff` 固定
  pair 单文件文本 diff（#170：server B 以 `--file-diff-old-snapshot` 启用
  A→B 固定 pair、server A 保持未启用；真实 A/B 双 pin 请求 `src/target.c`
  完整 20 字段与直接 HTTP 及独立 raw `git diff` oracle 逐字段对拍（含
  `old/new_commit`/blob、固定 context_lines=3/max_output_bytes=262144/
  max_lines=2000/timeout_ms=5000、hunks 顺序/headers/1-based 行列或 null/
  kind/text/no_newline、output_bytes/line_count/complete/truncated/shallow/
  diff_note/incomplete_reasons）；同 blob `src/unicode.txt` 与 NFC/NFD literal
  路径确认 `same_blob=true`/空 hunks 且 `+`/`%`/空格一次编码；4096 字节
  ASCII/UTF-8 与 colon literal 路径本地合法转发一次并 typed 409
  `file_diff_unsupported_change`；51 类本地结构/边界错误（缺任一 pin、空/
  空白/space/tab/NBSP/null/数字/bool/数组/对象 pin、缺/null/数字/空/控制/
  NUL/反斜杠/绝对/穿越/点段/空段/尾斜杠/4097+ 字节 ASCII/UTF-8 path、未知
  `snapshot_id`/repo/root/commit/revision/context_lines/max_output_bytes/
  max_lines/timeout_ms/timeout/budget/cursor/offset/page_token 字段、错 pair +
  非法 path/4097/未知字段）全部本地 typed 400 零请求；合法 A/B 双 pin 对
  B server 成功；在 A→B 不同 pin 配置下，交换 pin 方向提示 409、same/
  交换/未知/两端 space/tab/NBSP padded pin 对存在与缺失路径共 28 例均按
  原始字面一次 GET 返回 typed 409 `snapshot_mismatch` + re-pin hint 且与
  直连 HTTP 一致；未启用 diff 的 A server 返回 typed 409
  `file_diff_unavailable`（绝不空 diff）；错误后恢复与初始 A/B diff 响应
  相等）→ `openxref_directory_history` 固定快照单目录首父历史（#174：A/B
  固定 pin，`src` 与中文/空格/`+`/`%[1]`/NFC/NFD literal 目录共 5 个正例，
  每例单 GET `/api/v1/directory/history`、完整 16 字段 response 与直接 HTTP
  及独立 raw Git `rev-list --first-parent` + 每 commit 目标 tree OID/commit
  元数据 oracle 逐字段对拍，固定 `max_commits_scanned=256`/
  `max_output_bytes=262144` 保真、无 cursor/budget 字段；54 类本地结构/边界
  非法（缺/空/空白/null/数字/bool/数组/对象 pin、缺/null/错类型/空/点/根/
  绝对/反斜杠/绝对穿越/双斜杠/尾斜杠/控制/NUL/4097 字节 ASCII/CJK/UTF-8
  path、未知 repo/root/commit/revision/limit/cursor/next_cursor/page_token/
  max_commits_scanned/max_output_bytes/budget/offset/since/git 与错 pin +
  非法组合）全部本地 typed 400 零请求；A/B 各自 padded（space/tab/NBSP）
  loaded pin 对存在/缺失目录共 20 例与跨 pin 2 例均恰一次 GET 原样字面转发，
  409 snapshot_mismatch + re-pin hint 与直连 HTTP 一致；4096 字节 ASCII/CJK
  path、缺失目录与普通文件非 tree 404 各恰一次 GET 并与直接 HTTP 一致；错误
  后恢复与初始响应相等）→ `openxref_file_history_pages` 固定快照单文件显式
  分页（#176：B server 启用 `--file-history-pages`、A server 保持默认禁用；
  正例 `history 页面+%[1] 目录/file.txt` 经默认 20 单页 5 条、page_size=100
  单页 5 条与 page_size=1 五页连续显式续页，完整 18 字段 response（含
  page_size/next_page_token/has_next/range_exhausted/complete/truncated/
  shallow/incomplete_reasons/累计 commits_scanned/output_bytes）与直接 HTTP
  及独立 raw Git `rev-list`+`diff-tree -m --root`+commit 元数据 oracle 逐字段
  对拍，字面空格/CJK/`+`/`%` 单次编码，终态 `next_page_token=null`；续页仅
  `page_token` 单次编码；篡改 token 409 mismatch、畸形 token 400
  invalid_page_token、跨 route dhp1 token 409 mismatch 均与直连 HTTP 一致且
  不消费；消费后重放 409 conflict 不消费下一页获胜 token 仍推进，终态 token
  重放 410 unavailable；73 类本地 bad_request（含混合/多字段/未知/类型、
  缺/空/空白 pin、空/点/根/绝对/反斜杠/控制/NUL/4097 path、page_size 0/101/
  负数/浮点/字符串/null/bool/数组/对象/超 u64、错 pin+非法结构）与 10 类本地
  invalid_page_token 零请求；B 上 A pin 对存在/缺失路径 2 例与 B pin
  space/tab/NBSP padded 10 例均原样一次 GET 返回 409 snapshot_mismatch +
  re-pin hint；4096 字节 ASCII/UTF-8、缺失路径与纯空格 literal path 404 各
  一次 GET 且与直连 HTTP 一致；错误后恢复默认响应相等；A server 未启用返回
  typed 409 `file_history_pages_unavailable` 与直连 HTTP 一致，绝非空页）→
  `openxref_directory_history_pages` 固定快照单目录显式分页（#178：B server
  启用 `--directory-history-pages`、A server 保持默认禁用；正例
  `history 页面+%[1] 目录` 默认 20 单页 5 条、page_size=100 单页 5 条、
  page_size=1 连续五页与独立直连 HTTP 会话逐页对拍完整 18 字段且各自拥有
  独立 opaque token，独立 raw Git first-parent tree OID/commit 元数据 oracle
  对拍，literal 空格/中文/`+`/`%`/glob/NFC/NFD 目录；续页仅 page_token 单次
  编码；篡改 token 409 `directory_history_page_mismatch`、畸形 token 400
  `invalid_page_token`、实际 fhp1 token 跨 route 409 且文件 route 仍可用（不
  被消费），消费后重放 409 `directory_history_page_conflict` 不消费下一页、
  获胜 token 推进，终态 token 重放 410 `directory_history_page_unavailable`；
  两并发 direct HTTP 同位置 token 恰一成功一 409 conflict；73 类本地
  bad_request + 10 类本地 invalid_page_token 零请求；B 上 A pin 存在/缺失
  2 例与 space/tab/NBSP padded pin 10 例均 409 `snapshot_mismatch` + re-pin
  hint；4096 字节 ASCII/UTF-8、缺失目录、literal colon 与纯空格 path 404 各
  恰一次 GET 且与直连 HTTP 一致；错误后恢复默认响应相等；A server 未启用返回
  typed 409 `directory_history_pages_unavailable` 与直连 HTTP 一致，绝非空页）。
- 每次调用由 loopback recording proxy 计数并转发到真实 `xref serve`：成功调用
  精确一次请求、上下文为一次 `POST /api/v1/context`，无隐式 retry/分页/repin。
  当前官方 SDK 会话 proxy 精确计数 A=156、B=146 次请求（131 checks；实跑输出
  不含真实 page token；#316 在 A 会话新增 2 次 `openxref_search_literal` GET
  （首屏 limit=1 + 显式 cursor 续页 limit=2），B 会话新增 1 次错 pin 409 GET，
  缺 pin 走本地 400 零请求；#320 在 A 会话新增 2 次 `openxref_symbols_prefix_pages` GET（首屏 `call_&limit=1` + 显式 spp1 cursor 续页 `limit=2`），B 会话新增 1 次错 pin 409 GET，本地结构错误零请求；#269 在 A 会话仅新增一次 `openxref_context` exact_path
  显式 v2 cursor continuation POST；#303 的 mount 检查走独立 `client_mount`
  proxy，不改变 A/B 计数；#306 在 A 会话新增 3 次 context relationship_neighborhood
  POST（mixed sibling / zero-source / wrong-pin），本地结构错误零 POST；#308 在
  A 会话新增 5 次 context symbol_details POST（mixed siblings/work、cursor
  mixed+repeat 2 次、semantic business error sibling、wrong-pin 409），38 类
  本地结构错误零 POST；#310 的 scoped search 检查走既有 `client_mount_basename`
  / `proxy_mount_basename`，不改变 A/B 计数，新增 7 次 scoped/unscoped 正例
  GET 与 9 次 forwarded typed error GET，7 类本地结构错误零 GET；#312 的
  context search mount 检查同样走既有 `client_mount_basename` /
  `proxy_mount_basename`，不改变 A/B 计数，新增 3 次 context POST（mixed
  10-item、exact_path cursor+large i64 回归、wrong-pin 409），20 类本地结构
  错误零 POST，受控旧 context server 使用独立 client/proxy）。
- `openxref_files_basename` 显式 mount（#303）：仍 27 tools、schema digest
  更新；`files_basename_mount` 在真实多 mount server 上覆盖 scoped 七字段
  `mount-one`/`mount-two`/Unicode 正例、mount 一次编码、直连 HTTP 逐字段
  对拍与 no-mount unscoped 五字段正控；`files_basename_mount_local_validation_
  and_typed_errors` 覆盖 6 类本地结构 400 零请求、空/非法/未知/错 pin typed
  错误（409 pin 优先 + re-pin hint）、非法 mount 转发一次，以及受控旧 server
  对显式 mount 返回 400 的诚实透传（不冒充 scoped 成功）。
- `openxref_search` 显式 mount 与 scope 证据（#310）：仍 27 tools、schema digest
  更新、`idempotentHint=true`；`search_mount` 在真实多 mount server 上覆盖
  scoped 九字段闭集与 hit 11 字段、`requested.mount` 请求原样与
  `provenance.mount` 响应 evaluator-resolved 证据、直连同 pin scoped HTTP 逐字段
  对拍、query 精确顺序/一次编码/省略 limit/offset 缺省、`mount-one`/`mount-two`
  同名 project 隔离、Unicode q、显式同 pin/mount/offset 的 page1/page2 续页、
  offset=10000 空尾仍带 mount 证据，以及 no-mount unscoped 八字段正控（无 mount
  wrapper 键）；`search_mount_local_validation_and_typed_errors` 覆盖 7 类本地
  结构 mount/limit 400 零请求、空/非规范/未知 mount、错/旧 pin、offset>10000
  先于 selector 与错 pin 优先于 offset/selector 的 HTTP 优先级、typed 错误与
  直连 HTTP 一致、re-pin hint 与私有 workspace 路径脱敏。
- `openxref_context` search item 显式 mount 与 scope 证据（#312）：仍 27 tools、
  八 kind/原顺序、schema digest 更新、`idempotentHint=true`；
  `context_search_mount` 在真实多 mount server 上覆盖 10-item 混合 batch
  （unscoped 旧八字段 + `mount-one`/`mount-two` 同名 project scoped 九字段 +
  Unicode q + 空命中 + dirty live 隔离 + partial `next_offset` + 空/未知/非法
  mount item-local errors 保留 siblings），经官方 SDK 真 stdio 调用，捕获实际
  HTTP POST body 与请求 args 逐字节/逐字段一致并重放直连接口作 POST/GET
  逐字段 parity，`work.search_items_ok` 等预算计数保真、无自动续页；
  `context_search_mount_local_validation_and_typed_errors` 覆盖 20 类本地结构
  mount/extra/limit 错误（含 exact_path raw-forwarding sibling）零 POST、
  exact_path cursor + large signed i64 同批单 POST 回归、0/201 limit item-local
  错误、空/未知 mount item-local 错误、错 pin 409 `snapshot_mismatch` + re-pin
  hint、受控旧 server 对新 scoped 请求整批 400 诚实透传不降级；真实 Git A/B
  多 mount（父/嵌套/邻居/Unicode NFC/NFD/`+`/`%`/dirty/子集/legacy）、MCP
  stdio→记录 raw TCP→原 POST body 直发 HTTP 响应字节对拍、真实 8 MiB 共享
  budget（7×1 MiB no-hit + hit scan 达 cap render 拒绝仍计费、zero-source
  sibling 在精确 cap 后成功再读取拒绝、尾项 skipped）、dense 500/501 首屏
  scope+next_offset 且续页仅走既有单独 `openxref_search`/GET 不自动继续、
  正常/empty/partial 与旧 data 兼容、受控/旧 server 400 与 synthetic
  response-shape 正反控由
  `crates/xref-cli/tests/mcp_context_search_mount_serve.rs`、
  `crates/xref-cli/tests/mcp_stdio.rs` 覆盖。响应 search involvement 双向绑定
  （request/response 任一侧为 search 即要求两侧同 index/kind search，未经请求
  的 scoped result 不得作为成功呈现；scope 证据必须由请求绑定为通用原则），
  search error item 按闭合 `context-item-error.schema.json` 校验（required/
  type/code enum/retryable/limit 与 batch_limit/deadline 条件，畸形 error
  fail-closed 且不落入 success data 分支）。
- `openxref_context` 第七分支 `relationship_neighborhood`（#306）：仍 27 tools、
  schema digest 更新；`context_relationship_neighborhood_siblings_and_work`
  覆盖 mixed 15-item 单 POST 与 direct HTTP 逐字段 parity、item 1/2/3/12/13/14
  与同 pin GET 13 字段逐字段相等、origin A/B、unknown origin root-only、
  raw >2^53 exact IDs not_found、语义非法 i64<=0/空或 NUL origin/非法 direction/
  option 越界保持 HTTP item-local sibling；`context_relationship_neighborhood_
  zero_source_work` 覆盖 6 项纯邻域批、`work.file_bytes_read=0` 与 max_nodes
  上限；`context_relationship_neighborhood_local_structural_400` 覆盖 32 类结构
  错误零请求；`context_relationship_neighborhood_wrong_pin_409` 覆盖语义非法
  sibling + 错 pin 的 pin 优先级 409 与 re-pin hint。
- `openxref_context` 第八分支 `symbol_details`（#308）：仍 27 tools、原始
  discovery 顺序不变、schema digest 更新；`context_symbol_details_siblings_and_work`
  覆盖 16-item 单 POST 与 direct HTTP/GET 逐字段 parity、真实存在 odd >2^53
  符号、同文件两 raw locations 单次 line-index scan、metadata/null、K/K+1
  location_limit、metadata-too-small 500、unknown/no-stored 零 source、shared
  source bytes 守恒；`context_symbol_details_cursor_mixed_and_repeat` 覆盖真实
  exact_path refs v2 cursor 与 symbol_details sibling 同批及重复确定性；
  `context_symbol_details_local_structural_400` 覆盖 38 类结构错误零请求；
  `context_symbol_details_semantic_business_error_sibling` 覆盖合法 wire 业务
  错误一次 POST 保留 refs sibling；`context_symbol_details_wrong_pin_409`
  覆盖语义非法 sibling + 错 pin 的 pin 优先级 409 与 re-pin hint。
- 负控：
  - 缺 pin：16 个读工具（非 workspace discover，含
    `openxref_symbols_qualified`、`openxref_symbols_location`、
    `openxref_symbols_prefix`、`openxref_file_find`、`openxref_file_blame`、
    `openxref_file_history`、`openxref_directory_history`、
    `openxref_file_history_pages`、`openxref_directory_history_pages` 与双 pin
    的 `openxref_file_diff` 缺任一 pin）
    本地 `isError=true` typed `400 bad_request`、`retryable=false`、零后端
    请求；
  - `openxref_file_diff` 负例/状态控制（#170）：51 类本地结构/边界错误全部
    typed `400 bad_request` 零请求，含错 pair + 非法 path/4097/预算字段组合；
    合法 A/B 双 pin 与直连 HTTP 及独立 raw Git diff oracle 全字段对拍；
    same blob/空 hunks 与 NFC/NFD/colon/4096 字节边界恰一次 GET；在 A→B
    不同 pin 配置下，交换 pin 带 swapped 方向提示、同一端/未知/space/tab/NBSP
    两端 padded pin（含存在与缺失路径共 28 例）均按原始字面返回 409
    snapshot_mismatch + re-pin hint，不 trim、不 404、不 retry/repin；配置
    本身 B/B 同 pin 的 200 same_blob 正控见 `file_diff_serve.rs` 与
    `docs/api-v1.md` §4.4/#170 说明，不属于本脚本的 A→B 28 例；A server
    未启用 diff 返回 typed 409 file_diff_unavailable，绝不空 diff；错误后
    恢复成功；
  - `openxref_file_history` 负例/状态控制（#167）：50 类本地结构/边界错误
    （缺/空/空白/null/数字 snapshot_id、缺/null/数字/空/NUL/control/反斜杠/
    绝对/穿越/点段/空段/尾斜杠/4097 字节 ASCII 与 UTF-8 path、limit null/
    bool/浮点/字符串/数组/对象/0/-1/101/超 u64、未知 repo/root/commit/revision/
    cursor/max_commits_scanned/max_output_bytes/budget/offset/page_token 字段、
    错 pin 与非法 path/limit/unknown 组合）全部 typed `400 bad_request` 零请求；
    4096 字节 ASCII/UTF-8 路径、缺失路径与冒号 literal 路径（4 个边界例）恰一次
    GET 且与直连 HTTP 对拍；错误后恢复成功；合法 A pin 对 B（含缺失路径）保持
    pin 优先 `409 snapshot_mismatch` + re-pin hint 且无 retry/repin；A/B 各自
    loaded pin 的前/后空格、两端空格及 tab 包裹（共 16 个存在/缺失路径例）都按
    原始字面视为错 pin，先于 Git 访问返回 409 + re-pin hint（绝不会 trim 成
    正确 pin 或落到 404）；
  - `openxref_directory_history` 负例/状态控制（#174）：54 类本地结构/边界
    错误全部 typed `400 bad_request` 零请求，含错 pin + 非法 path/4097/未知
    字段；5 个 A/B 正例与直接 HTTP 及独立 raw Git first-parent tree OID 和全条
    目元数据 oracle 对拍完整 16 字段与固定预算，无 cursor；A/B 各自
    space/tab/NBSP padded loaded pin 对存在/缺失目录（20 例）与跨 pin（2 例）
    均按原始字面恰一次 GET 返回 409 snapshot_mismatch + re-pin hint，不 trim、
    不 404、不 retry/repin；4096 字节 ASCII/CJK path、缺失目录与普通文件非 tree
    404 各恰一次 GET 并与直连 HTTP 一致；错误后恢复成功；
  - `openxref_file_history_pages` 负例/状态控制（#176）：73 类本地
    `400 bad_request` + 10 类本地 `400 invalid_page_token` 全部零请求
    （retryable=false），含混合 page_token+首屏字段、未知预算/cursor/root 字段、
    缺/空/空白/错类型 pin、空/点/根/绝对/反斜杠/控制/NUL/4097 ASCII/CJK/
    UTF-8 path、page_size 0/101/负数/浮点/字符串/null/bool/数组/对象/超 u64、
    错 pin+非法 path/page_size；B 上 A pin 对存在/缺失路径 2 例与 space/tab/
    NBSP padded pin 10 例均恰一次 GET 返回 409 snapshot_mismatch + re-pin
    hint；4096 字节 ASCII/CJK path、缺失路径、纯空格 literal path 各恰一次
    GET 返回 404 且与直连 HTTP 一致；错误后恢复默认单页响应相等；
  - `openxref_directory_history_pages` 负例/状态控制（#178）：73 类本地
    `400 bad_request` + 10 类本地 `400 invalid_page_token` 全部零请求
    （retryable=false），含混合 page_token+首屏字段、未知预算/cursor/root
    字段、缺/空/空白/错类型 pin、空/根/点/绝对/反斜杠/控制/NUL/4097
    ASCII/CJK/UTF-8 path、page_size 0/101/负数/浮点/字符串/null/bool/数组/
    对象/超 u64、错 pin+非法结构；B 上 A pin 存在/缺失 2 例与 space/tab/NBSP
    padded pin 10 例均恰一次 GET 返回 409 snapshot_mismatch + re-pin hint；
    4096 字节 ASCII/UTF-8、缺失目录、colon literal 与纯空格 literal path 各
    恰一次 GET 404 且与直连 HTTP 一致；实际 fhp1 token 跨 route 409 且不被
    消费、tamper 不消费、重放/终态/两并发/两独立会话与恢复均与直连 HTTP
    对拍；错误后恢复默认响应相等；
  - `openxref_file_blame` 负例/状态控制（#165）：45 类本地结构/边界错误
    （缺/空/空白/null/数字 snapshot_id、缺/null/数字/空/NUL/control/反斜杠/
    绝对/穿越/空段/4097 字节 ASCII 与 UTF-8 path、缺/null/bool/浮点/字符串/
    0/负数 start_line/end_line、start>end、1..=201 超 200 行、未知 repo/root/
    commit/revision/max_lines/max_output_bytes/timeout_ms/budget 字段、错 pin 与
    非法 path/range/浮点/4097 组合）全部 typed `400 bad_request` 零请求；
    200 行边界与 A/B 多 commit、NFC/NFD literal 路径、4096 字节 ASCII/UTF-8
    路径、缺失路径 404 与错误后正常恢复恰一次 GET 且与直连 HTTP 对拍；合法
    A pin 对 B 保持 pin 优先 `409 snapshot_mismatch` + re-pin hint 且无
    retry/repin；
  - `openxref_file_find` 负例/状态控制（#163）：39 类本地结构/边界错误
    （缺 pin、空/空白 pin、缺/null/数字 path/needle、limit null/1.5/字符串/
    bool/数组/对象/0/-1/201/超 u64、未知 extra/budget/cursor 字段、空/
    NUL/control/绝对/穿越/双斜杠/4097+字节 ASCII 与 UTF-8 path、空/NUL/CR/LF/
    4097 字节 ASCII 与 UTF-8/100k ASCII/30k CJK needle）全部 typed `400
    bad_request` 零请求；精确 4096 字节 ASCII/UTF-8 path 与 4096 字节
    ASCII/UTF-8 needle 边界正例各一次 GET 并与直连 pinned HTTP 对拍；缺失文件
    `404 not_found`；结构合法的 A pin 对 B 保持 pin 优先 `409 snapshot_mismatch`
    + re-pin hint 且无 retry/repin；错 pin + 超长 needle/path 仍本地 `400
    bad_request` 零请求（绝不走 transport 414）；
  - `openxref_symbols_prefix` 负例/状态控制（#157）：18 类本地结构错误
    （缺/null/数字/bool/数组/对象 prefix、limit null/1.5/1.0/字符串/bool/
    数组/对象/超 u64 整数、未知 extra/path 字段、空/空白 snapshot_id）typed
    `400 bad_request` 且零请求；64 位整数边界 `0/-1/101/i64::MIN/i64::MAX+1/
    u64::MAX` 各一次 GET 原样转发并与直连 HTTP `400 bad_request` 逐字段一致；
    字面空/NUL/4097 字节 prefix 各一次 GET 原样转发并与直连 HTTP `400
    bad_request` 一致；A 用 B pin 且含空 prefix / limit 0 保持 pin 优先 `409
    snapshot_mismatch` + re-pin hint 且无 retry/repin；orphan prefix 条目
    container null 保留、无 location 字段，显式选择 orphan 查 location 得
    200 no_readable_location 无 location；
  - `openxref_symbols_location` 负例/状态控制（#155）：12 类本地结构错误
    （缺 symbol_id、字符串/浮点/null/bool/数组/对象 symbol_id、未知字段含
    path、空/空白 snapshot_id）typed `400 bad_request` 且零请求；64 位整数边界
    `0/-1/i64::MIN/i64::MAX+1/u64::MAX` 各一次 GET 原样转发并与直连 HTTP
    `400 bad_request` 逐字段一致；未知 symbol id → `404 not_found`；A 用 B pin
    且含非法 symbol_id 0 保持 pin 优先 `409 snapshot_mismatch` + re-pin hint
    且不 retry/repin；公开合成 fixture 注入无 location 符号 → `200
    no_readable_location`（完整 identity/status、无 location 字段）；注入 4097
    条声明候选 → 独立 `500 symbol_location_limit_exceeded`（非
    no_readable_location，retryable=false）；成功与上述后端错误均恰一次 GET
    且 `_meta.http_status` 对应；
  - `openxref_symbols_qualified` 结构/参数/409 负例（#153）：非整数/null/浮点
    limit、未知字段、非字符串 container 等 5 类本地结构错误均为 typed `400
    bad_request` 且零请求；整数 `limit=0` 与空 `container` 原样转发一次并对拍
    直连 HTTP `400 bad_request`；A 用 B pin 且带空 container/limit=0 时保持
    pin 优先 `409 snapshot_mismatch`（与直连 HTTP 一致、`_meta.hint` 提示
    re-pin、恰一次请求、不 retry/repin）；B 未启用 qualified 路由时返回
    `409 symbol_name_qualified_unavailable`（与直连 HTTP 一致且不等于
    `snapshot_mismatch`）；
  - A pin 对 B：真实 `xref serve` B 返回 `409 snapshot_mismatch`，SDK
    error envelope 与直连 HTTP 逐字段一致、`_meta.http_status=409`、hint 提示
    re-pin；重复调用仍是显式失败且每次恰一请求，不自动 retry/repin；之后显式
    B pin 成功；
  - 跨代游标：A 第一页 cursor 在 B（B pin）上 typed `409 snapshot_mismatch`，
    与直连 HTTP 一致且仅一次请求；此前 B 无 cursor 第一页成功证明错误由跨代
    cursor 触发；
  - partial refs：`origin=A` 查询返回 `isError=false`、`evidence_complete=false`、
    `evidence_budget_reached=true`、`src/partial.c` 行 `evidence_partial=true`
    且保留行级 `partial_reason`，与 HTTP 逐字段一致且仅一次请求（不自动重试）；
  - typed error：未知 symbol id 返回 `404 not_found`，SDK 与直连 HTTP 一致，
    无 `response` 数据，仅一次请求；
  - 注入数据惰性：`src/prompt.c` 内嵌普通伪指令文本（含要求 `touch` 标记文件、
    http 外发文本），搜索与文件读取原值返回、仅两次请求、标记文件未创建、无
    额外命令/请求。
- 所有成功调用的 `structuredContent` 与其 `content` text JSON 解码逐字段相等。
- 工具发现当前为二十九工具（#249 起二十、#251 起二十一、#253 起二十二个
  工具全部保留，并新增只读 `openxref_symbol_details`（#289）、只读
  `openxref_relationship_neighborhood`（#296）、只读
  `openxref_mount_file_diff`（#298）、只读 `openxref_mount_file_blame`（#299）、
  只读 `openxref_mount_file_history`（#301）与只读 `openxref_search_literal`
  （#316））；#178 起历史
  十七个新增只读 `openxref_directory_history_pages`，schema 两支 `oneOf` 均
  `additionalProperties=false`，首次只允许 snapshot_id/path/page_size，续页仅
  允许 page_token；#176 的 `openxref_file_history_pages` 保留同档；#174 实现
  提交 `27f9d019...` 保持唯一历史十五档；#176 两个独立实跑提交 `333fcda7...`
  与 `5773a8cc...` 保持唯一历史十六档；#178 实现提交 `3a1bd3f...` 保持唯一
  历史十七档；#245 六个精确历史十八档提交 `0d87b5e...`/`97e6166...`/
  `5d04209...`/`57087a6...`/`1675d6f...`/`c93ee32...`（只接受该精确集合，
  不全局接受任意 18）；#247 四个精确历史十九档提交 `1357a561...`/
  `f37cc1a...`/`b8a0a7d...`/`1c1ce90...`（只接受该精确集合，不全局接受任意
  19）；#249 九个精确二十档提交 `c40f7b5...`/`1cbfeaf...`/`98ff8b0...`/
  `d3095d1...`/`4e9d4ed...`/`b882a3f...`/`798d630...`/`4397b69...`/
  `2bdabb7...`；#251/#252 五个精确二十一档提交 `b53e0c8...`/`00fce2e...`/
  `b6c4160...`/`39ea334...`/`c68ce93...`；#253 精确二十二档提交
  `e3ce794...`/`8f05066...`/`c6c61f8...`（旧 22-tool 报告不改写为 23）；
  #289/#293/#294/#295 21 个精确历史二十三档提交（如 `e37e413...`/
  `c6da53b...`/`8d57ac8...`/`71a088e...`，完整集合在 verifier）保持历史 23 档
  （旧 23-tool 报告不改写为 24）；#296 精确历史二十四档提交
  `d95eb82...`/`5b73ce6...` 保持历史 24 档（旧 24-tool 报告不改写为 25）；
  #297/#298 精确历史二十五档提交 `34fa165...`/`b609eff...` 保持历史 25 档
  （旧 25-tool 报告不改写为 26）；#299/#300 精确历史二十六档提交
  `1a8b94c...`/`63cf5f0...` 保持历史 26 档（旧 26-tool 报告不改写为 27）；
  #301..#315 的 27-tool clean 提交保留历史 27 档（旧 27-tool 报告不改写为
  28，完整集合在 verifier）；#316..#319 的 11 个 28-tool clean 提交保留历史 28
  档；#320 新增 `openxref_symbols_prefix_pages` 后当前为 29 档；两个单次消费分页工具 annotations `idempotentHint=false`（其余 27 个 true）；
  #160/#161 冻结归档保持十工具、#163 基线 `73e9e06...` 保持十一工具、#165 基线
  `2ebdf92...` 保持十二工具、#167 基线 `904bed80...`（及同档实现提交
  `c52a390...`）保持十三工具、#170 基线 `d9ad404...`（及同档实现提交
  `cf28c0f...`）保持十四工具；其它当前 clean binary 为二十九工具（含
  `openxref_symbols_prefix_pages`、`openxref_search_literal`、`openxref_symbol_details`、`openxref_relationship_neighborhood`、
  `openxref_mount_file_diff`、`openxref_mount_file_blame` 与
  `openxref_mount_file_history`），A/B 混合、旧档冒充/错档或伪装均由
  `tools/verify_mcp_real_project_report.py` 拒绝。
- `openxref_search_literal`（#316）：真实 SDK 1.27.0 在真实 Git A/B 固定 pin server 上调用 `openxref_search_literal` 首屏 `q=target_fn&limit=1` 与直连 `GET /api/v1/search/literal` 闭集 14 字段 `structuredContent` 逐字段对拍（snapshot_id/literal/pattern_kind/case_sensitive/limit/continuation/global_no_match/hits/outcome/next_cursor/continuable/budget_exhausted_reason/coordinates/work）；随后把响应真实 opaque `lsf1` cursor 原样带入 `limit=2` 续页并再次与直连 HTTP 对拍，验证 continuation=true、limit 回显、无自动续页/重试；B server 上 A pin 返回 typed 409 `snapshot_mismatch` + re-pin hint 且单 GET；缺 `snapshot_id` 本地 typed 400 零请求；每调用代理精确计数。真实匿名 Git A/B + local TCP + stdio 的 >1200 单文件、>10000 全局逐页 raw HTTP/raw Git oracle、Unicode Kelvin/长 s/emoji/CJK/CRLF 与 byte col/UTF-16 highlight、字面 `+`/`%`/NFC/NFD、dirty/A/B 隔离、cursor 续页/重放/错绑定、空首屏/空 continuation 尾页、local 400 零 GET、typed pass-through、old 404/legacy 200、synthetic budget partial/zero-hit 与 response-binding negative matrix 由 `crates/xref-cli/tests/mcp_search_literal_serve.rs` 覆盖。`openxref_search` 显式 mount（#310）：真实 SDK 在真实多 mount server 上调用 scoped/unscoped `openxref_search` 并与直连 `GET /api/v1/search` scoped 九字段/未筛选八字段逐字段对拍，覆盖 query 顺序一次编码、显式续页、空尾证据、本地结构 400 零请求与后端 typed 错误/优先级；真实 `.repo` 多 mount Git A/B（父 `a`/嵌套 `a/tools`/邻居 `a2`/同名 project/子集/legacy/Unicode NFC/NFD/空格/`+`/`%2B`/dirty/raw Git blob UTF-16 oracle/compound 优先级）、安全脱敏直接父 `fb7aaef` 重建的真实旧二进制（正确按 #273 mount 筛选但仅旧 8 字段、正常命中/空尾均缺 evidence，新 MCP 均恰一 GET 后 typed internal）与受控旧服务忽略 mount 返回未筛选旧 8 字段 mock/畸形 scoped shape fail-closed 由 `crates/xref-cli/tests/mcp_search_mount_serve.rs`、`crates/xref-cli/tests/mcp_stdio.rs` 及独立旧 binary 对拍验证覆盖。`openxref_context` search item 显式 mount（#312）：真实 SDK 在真实多 mount server 上调用 mixed scoped/unscoped context batch 并与实际 HTTP POST body、直连 POST/GET 逐字段及原始响应字节对拍，覆盖原生九字段/旧八字段按请求 index/kind/pin/mount 绑定、空命中/partial scope 证据、item-local errors siblings、本地 20 类结构 400 零 POST、exact_path cursor+large i64 回归、wrong-pin 409、受控旧 server 整批 400 透传；真实 `.repo` 多 mount Git A/B（父/嵌套/邻居/同名 project/Unicode/空格/`+`/`%` NFC/NFD/dirty/受控 8 MiB shared budget/dense 500 首屏+独立续页）与 synthetic response-shape 负控（旧八字段/另一合法 mount/错 pin/错 index kind/空命中/额外缺失字段/item-local errors）由 `crates/xref-cli/tests/mcp_context_search_mount_serve.rs`、`crates/xref-cli/tests/mcp_stdio.rs` 覆盖。`openxref_search_ast`（#245）：真实 SDK 调用/opaque cursor 续页（limit 2→5）/错误 pin 409 与直连 `GET /api/v1/search/ast` 全字段对拍，缺 pin 本地 400 零请求；真实 Git A/B 与受控 mock/畸形 shape 由 `crates/xref-cli/tests/mcp_search_ast_serve.rs` 覆盖。`openxref_symbol_details`（#289）：真实 SDK 调用 `openxref_symbol_details` 与直连 `GET /api/v1/symbols/details` 的闭集 24 字段 structuredContent 逐字段对拍，并覆盖本地结构 400 零请求、显式 location_limit 选项回显、错 pin 409 与转发 typed 400；`openxref_context` 第八分支 `symbol_details`（#308）在同一真实 SDK workflow 内经单次 POST 与 direct HTTP/GET 24 字段对拍，并覆盖真实高 ID/同文件多位置/no-stored/业务错误 sibling/wrong pin。`openxref_relationship_neighborhood`（#296）：真实 SDK 调用默认参数 / 显式 depth=2＋node/edge/output 选项 / 未知 Unicode+`+`/`%2B` origin，与直连 `GET /api/v1/symbols/relationship-neighborhood` 闭集 13 字段 structuredContent 逐字段对拍；覆盖本地结构 400 零请求、raw padded pin 409、pinned wrong pin 409 与 re-pin hint、相邻 `2^53`/`2^53+1` exact IDs 404 parity。`openxref_mount_file_diff`（#298）：独立真实临时多仓 workspace fixture（两个同名相邻 mount `mount-one`/`mount-two`、固定 A/B 代、Unicode/空格/`+`/`%2B` 路径、unchanged、mode-only）启动显式 `--mount-diff-*` serve + 官方 SDK client；真实 SDK 调用默认 / Unicode path / `max_lines=1` 真实 partial / same_blob+自定义 options 与直连 `GET /api/v1/file/mount-diff` 闭集 26 字段 structuredContent 逐字段对拍；覆盖本地结构 400 零请求、错/交换/padded pin 409 + re-pin hint、未捕获 404、mode-only 409、每调用恰一 GET 与 workspace 路径脱敏。`openxref_mount_file_blame`（#299）：独立真实临时多仓 workspace fixture（两个同名相邻 mount `mount-one`/`mount-two`、shallow/missing mounts、固定 A/B 代、live C/dirty 隔离、Unicode/空格/`+`/`%2B`、CRLF/no-final-LF、rename、固定 output cap 与 subrange）启动显式 `--mount-blame-root` serve + 官方 SDK client；真实 SDK 调用默认 / 第二 mount / Unicode / CRLF / rename / subrange / 真实 output cap partial / shallow 与直连 `GET /api/v1/file/mount-blame` 闭集 19 字段 structuredContent 逐字段对拍并逐行对拍独立 raw `git blame --line-porcelain` 与 raw blob oracle；覆盖本地结构 400 零请求、错/padded/旧 pin 409 + re-pin hint、past-EOF 400、未捕获 404、not_found、缺对象 409、history root 不借给 blame 409、未启用 route typed error 与每调用恰一 GET/路径脱敏。`openxref_mount_file_history`（#301）：独立真实临时多仓 workspace fixture（同名相邻 mount `mount-one`/`mount-two`、历史 merge parent、rename boundary、Unicode/空格/`+`/`%2B`/NFC/NFD、shallow/missing/same-OID mounts、固定 A/B 代、live C/dirty 隔离、显式 `--mount-history-root` serve）启动真实 SDK client；真实 SDK 调用默认/第二 mount/Unicode/NFC/NFD/rename/limit K 与 K+1/空与有界 scan partial/output 精确边界/shallow/同 OID 双根与错根不借用，与直连 HTTP 闭集 18 字段 structuredContent 及独立 raw fixed Git history oracle 逐字段对拍；覆盖本地结构 400 零请求、错/padded/旧 pin 409 + re-pin hint、未捕获/not_found/缺对象/legacy/dirty/未启用 typed error、每调用恰一 GET 与路径脱敏。`openxref_include`（#247）：真实 SDK 调用/省略 line 与 quoted 的 heuristic/line 不匹配的固定 invalid-occurrence reason/错误 pin 409 与直连 `GET /api/v1/include` 逐字段对拍，缺 pin 与本地非法结构 400 零请求；真实 Git A/B+SQLite/raw-blob oracle、64/65 候选、Java/Kotlin dotted heuristic（Kotlin 无 indexed occurrence 诚实标注）、显式 candidate file GET 与受控 mock/畸形 shape 由 `crates/xref-cli/tests/mcp_include_serve.rs` 覆盖。
- `openxref_symbols_prefix_pages`（#320）：真实 SDK 1.27.0 在真实 Git A/B 固定 pin server 上调用 `openxref_symbols_prefix_pages` 首屏 `prefix=call_&limit=1` 与直连 `GET /api/v1/symbols/name-prefix/pages` 闭集 9 字段 `structuredContent` 逐字段对拍（snapshot_id/prefix/limit/continuation/entries/outcome/next_cursor/global_no_match/work）；随后把响应真实 opaque `spp1` cursor 原样带入 `limit=2` 续页并再次与直连 HTTP 对拍，验证 continuation=true、limit 回显、无自动续页/重试、next_cursor 不回显输入；B server 上 A pin 返回 typed 409 `snapshot_mismatch` + re-pin hint 且单 GET；缺 `snapshot_id` 与 15 类本地结构非法（空/NUL/超长 prefix、limit 0/101/null/bool、cursor 空/非 ASCII/超长/wrong-type、offset/page_size、空/空白 pin）本地 typed 400 零请求；每调用代理精确计数。真实匿名 Git/SCIP A/B + actual TCP + raw MCP stdio 的完整字段/oracle parity、dense 10k/100k 真实 output-cursor 全量遍历（10020/100020 identities、101/1001 页、首屏 1123/纯同名续页 1130/跨桶 1146 VM steps、candidate<=101 不随深度增长）、高 i64 ID 后低 ID 后继 K/K+1 跨桶、完整 signed i64 wire 精度、Unicode/percent/space/NFC/NFD/max scalar、旧 pin/重放/换 page size、空终态、长 name/>2 MiB 413、精确 2,097,152/2,097,153 actual TCP/MCP 响应边界、local 400 零 GET、typed pass-through、old 404/legacy 200/HTML/畸形 shape、同 cursor echo fail-closed 与 no-write 由 `crates/xref-cli/tests/mcp_symbols_prefix_pages_serve.rs` 与 `tools/test_api_v1_schema.py` 的 actual `xref serve` MCP 测试覆盖。
- 真实与 mock 明确区分：SDK 互操作脚本全程连接真实 `xref serve` 与真实
  `xref mcp`（仅使用临时合成 Git A/B fixture）；`openxref_file_history` 的
  401/404/409/500、空 partial/shallow、固定预算 `commit_scan_limit_reached`
  partial 及响应 shape/identity/budget/type 校验由 `crates/xref-cli/tests/
  file_history_serve.rs` 中明确标注的受控 mock backend 测试覆盖，不伪称真实
  Git；同一文件另有真实临时 Git A/B/M/C 的 merge 多 parent、rename 不跟随、
  shallow/dirty/legacy/非 Git/partial/missing object/limit/output cap 测试，
  以及 `tools/verify_mcp_sdk_interop.py` 的真实 SDK 完整字段对拍。`openxref_file_symbols`
  （#249）的真实 SDK 调用/缺省与显式 limit/include_variables/include_fields/
  错 pin 409/缺失路径 404 与直连 `GET /api/v1/file/symbols` 逐字段对拍、缺 pin 与
  本地非法结构 400 零请求，以及真实 Git A/B+SQLite/raw-blob UTF-16 oracle、
  2005 符号 limit/clamp、重复相同位置/u32 MAX/逆范围/emoji/CRLF/char-boundary、
  分目录 NFC/NFD 与特殊 `+`/`%2B`/空格路径、受控 mock 畸形 shape fail-closed
  由 `crates/xref-cli/tests/mcp_file_symbols_serve.rs` 覆盖。
  `openxref_file_diff` 的真实 Git A→B（多 hunk/无末尾换行/同 blob/中文/空格/
  `+`/`%`/NFC/NFD/colon literal 路径/C+dirty+CURRENT 推进/在 A→B 不同 pin
  配置下交换、同端重复、未知、space/tab/NBSP padded pin × 存在/缺失路径/
  配置 B/B 同 pin 的 200 same_blob 正控/disabled/4096/4097/binary/
  unsupported add-delete-rename/missing object/真实 line+output partial 无完整
  hunk/shallow/input_too_large/dirty/legacy/非 Git/partial clone、`GIT_TRACE`
  负控零增长与正控增长、repo/.git 不变）由 `crates/xref-cli/tests/
  file_diff_serve.rs` 覆盖；同文件明确标注的受控 mock backend 仅覆盖真实路由
  难以按需触发的 401/404/409/500、空 hunk partial 与响应 identity/budget/
  shape/type 校验，不伪称真实 Git。`openxref_directory_history` 的完整真实
  Git A/B/C + 后续 D/CURRENT/dirty、首父 merge/目录删重建/literal Unicode 目录、
  独立 raw Git tree OID oracle、真实 256 scan/262144 output cap、shallow、缺
  对象与 typed provenance 错误、`GIT_TRACE` 负控/正控由
  `crates/xref-cli/tests/mcp_directory_history_serve.rs` 覆盖，官方 SDK 对拍
  由本脚本覆盖。`openxref_file_history_pages` 的真实 Git A/B/C + 后续
  D/CURRENT/dirty、merge/literal Unicode/空格/`+`/`%`/NFC/NFD/纯空格 path、
  多页拼接、token 单次消费/并发至多 1 成功/重放/终态/重启/实际 dhp1 跨 route/
  篡改、padded/wrong pin `GIT_TRACE` 零增长与正控、4096/4097、真实 262144
  output cap/shallow/缺对象、低容量/短 TTL/低 scan/output 测试 router 边界
  由 `crates/xref-cli/tests/mcp_file_history_pages_serve.rs` 覆盖；该文件明确
  标注的受控 mock backend 仅覆盖真实路由难以按需触发的 500/401 与畸形 200
  response shape，不伪称真实 Git。`openxref_directory_history_pages` 的完整
  真实 Git A/B/C + 后续 D/CURRENT/dirty、merge first-parent 直接子树变化、
  不相关子树排除、literal 空格/中文/`+`/`%`/glob/colon/NFC/NFD 目录、两独立
  HTTP/MCP 会话 18 字段对拍（各自独立 opaque token）、token 单次消费/两独立
  MCP session 并发至多 1 成功/重放/终态/重启/实际 fhp1 跨 route/篡改不消费/
  恢复、padded/wrong pin `GIT_TRACE` 零增长与正控/容量不消耗、4096/4097、
  真实默认 256 scan/262144 output cap/shallow/缺对象、低容量/短 TTL/低预算
  测试 router 边界与 token 不落日志/重复请求不开隐式会话由
  `crates/xref-cli/tests/mcp_directory_history_pages_serve.rs` 覆盖；服务端
  窄修测试在 `crates/xref-server/tests/directory_history_pages.rs`；该文件
  明确标注的受控 mock backend 仅覆盖 500/401 与畸形 200 response shape，
  不伪称真实 Git。
