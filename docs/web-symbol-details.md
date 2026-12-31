# Web 固定快照选中符号的有界 details 面板（#291）

这是 Web 对既有默认只读 `GET /api/v1/symbols/details`（#286/#284）的最小
只读消费。仅修改 Web 读取/展示、测试与文档：不新增 HTTP/CLI/MCP/context/
索引/授权/graph 查询，不改变旧 Symbol prefix/substring/qualified 搜索语义、
候选打开位置流程、URL/history 协议或其它面板。

## 入口与能力发现

- 在 `Symbol name prefix`、`Symbol substring`、`Qualified symbol` 已绑定
  固定快照的候选结果行旁，每行提供原生可键盘访问的 `Details` 按钮
  （`.symbol-details-open`，带明确 `aria-label` / `aria-expanded` /
  `aria-controls`）。点击/Enter/Space 才打开该候选的面板；原有 `.hit` 行的
  打开位置/选定义动作、Arrow/Home/End/Tab/Enter 快速导航保持不变（`Details`
  按钮在 DOM 中位于全部结果行之后，以 CSS grid 与对应行视觉对齐，因此既有
  `Tab` 仍直接从当前结果行到下一结果行）。
- Capability 仅来自既有 `GET /api/v1/capabilities` 的
  `endpoints.includes('/api/v1/symbols/details')`；不新增 feature/limit，也
  不按其它搜索 capability 猜测支持。缺失/未知/加载失败时点击 `Details`
  显示 `.symbol-details-unavailable`（`data-error-code=symbol_details_unavailable`），
  说明 endpoints 未声明该路由、**零** details 请求、无 fallback。
- 延续现有正安全整数限制：候选 `symbol_id` 不是正 safe integer 时，不发送
  舍入后的请求，也不在 Details 面板/无障碍标签中把它渲染成真实 handle；
  点击显示本地 `.symbol-details-invalid-symbol-id`（`invalid_symbol_id`，零请求）。
- 每个成功渲染的面板绑定当前候选响应对象、search mode/query/container、固定
  pin、`viewEpoch`/`detailEpoch`/`searchRequestSeq`、结果批号与可见上下文。
  仅用户显式选择才发送**一次** `GET /api/v1/symbols/details`，query 恰好为
  `snapshot_id=<候选响应固定 pin>&symbol_id=<确切候选 id>`（一次
  `encodeURIComponent`，无 options/name/path/container/cursor 等额外参数）。
  不隐式读 CURRENT、不自动切换代、不自动续页/自动请求所有候选、不按名称
  重查。

## 请求生命周期与并发

- 独立 `symbolDetailsRequestSeq` + `activeSymbolDetailsRequest` +
  `currentSymbolDetailsPanel` 管理请求与面板。快速重复点击同一仍 pending
  的候选只保留一个请求；换候选/关闭/切搜索模式/切查询/打开文件/Back/
  Forward/applyUrlState/refresh 等路径都会递增序列、移除旧面板并恢复旧
  trigger 的 `aria-expanded=false`，迟到成功或错误不能覆盖新面板。
- 同一候选已 loading/loaded 再次点击只重新聚焦关闭按钮，不重复请求；错误/
  不可用状态可显式重试。面板关闭按钮（`.symbol-details-close`）用原生
  button，打开时聚焦关闭按钮，关闭时把焦点还给仍连接的 `Details` trigger。
  加载态 `.symbol-details-loading`（`role=status`），错误/不可用态
  `.symbol-details-error`（`role=alert`），窄窗/900x600 等视口下使用可换行
  网格、`min-width:0`、`overflow-wrap:anywhere` 与焦点可见样式，无水平裁切。
- 200 响应先做本地闭集验证再渲染：要求 24 字段顶层闭集、location 12 字段
  闭集、partial 5 字段闭集、work 11 字段闭集、精确安全整数/范围/顺序/
  `start_byte<end_byte`/line-col 与 byte 算术可行性、`locations_status` 与
  locations 长度和 no_stored 计数一致、partial 与 work 计数一致，并镜像
  #286 `check_symbol_details_data_semantics` 的 work/partial 守恒约束：
  `candidate_rows_read == accessed + (has_more?1:0)`、`has_more => accessed ==
  location_limit`、`returned + invalid <= accessed`；partial=null 要求
  `invalid=0/has_more=false/len(locations)==accessed`；location_limit 须
  `returned+invalid==accessed` 且 `has_more=true`/candidate=limit+1；
  invalid_location_rows 须 `returned+invalid==accessed`、`invalid>0` 且
  `has_more=false`（观察到 K+1 行却声称 inspected window completed 时拒绝）；
  output/source budget partial 要求 has_more=false、
  `len(locations)<location_limit` 且恰留一条未归因 accessed 行
  (`returned+invalid==accessed-1`)；`sqlite_vm_steps>0`、
  `line_indexes_built`/`line_index_bytes_scanned` 同为零或同为正，且满足返回
  distinct file_id 的最小 built/scanned 证据与可归因上界（含 output budget
  停止行至多 +1）。`output_bytes` 必须等于按库字段顺序与原始 UTF-8 重新生成的
  compact core JSON 实际字节数（`==work.output_bytes` 且 `<=max_output_bytes`）、
  固定算法名与默认 options 回显、响应 `snapshot_id`==请求 pin、
  `symbol_id`==所选候选且 metadata 身份 (`name/scheme/kind/lang/container`)
  与候选一致。任何不符都不展示成功内容，映射为
  `.symbol-details-response-mismatch`（502 `symbol_details_response_mismatch`）
  或 pin mismatch；错误不泄露本地路径。

## 展示语义

- 成功面板 `.symbol-details-panel`（`role=region`，`aria-label` 含候选名，
  `data-state`/`data-locations-status`/`data-partial`/`data-partial-reason`/
  `data-snapshot-id`/`data-symbol-id`）以纯 DOM 文本（`textContent`）展示：
  - 展示 #286 原始 metadata 全部字段：`snapshot_id`、`symbol_id`、
    `scheme`、`key`、nullable `raw_symbol`/`container`/`signature`/`params`/
    `scope`（null 显式显示 `null`）、`lang`、`name`、`kind`、`origin`/
    `confidence`（标注为 symbol row 原始值）、`is_local`、`internal_linkage`；
  - 每个 location 单独 `<li class="symbol-details-location">`，按 API raw
    `location_id` 严格升序逐条渲染，**不合并**同坐标不同 role/origin/
    confidence；分别显示 `location_id`、`file_id`、`path`、原始
    `role`/`origin`/`confidence`、`start_byte`/`end_byte`（0-based UTF-8
    half-open 字节偏移事实）与 `line`/`col`/`end_line`/`end_col`（1-based
    line、1-based **UTF-8 byte column**，明确标注 **not UTF-16**；CRLF 保留
    CR 在前一行、Unicode/emoji 按 UTF-8 字节计），不做坐标推断或精确
    UTF-16 selection；
  - 三态明确区分：`located`（至少一条已验证 location，仍只是有界窗口）、
    `no_stored_locations`（已知 handle 无存储 locations，locations 为空，
    不是未知 404）、`no_readable_location`（访问了候选行但无有效可读
    location，locations 为空，不是无存储也不是未知 404）；
  - 始终显示有界说明 `Bounded returned: N location(s); location_limit K` 与
    无确切总数声明（不冒充完整 definitions/declarations，无自动分页）；
    `partial=null` 明确显示 `partial: null`；非空 partial 显示四类 reason
    (`location_limit`/`output_byte_budget`/`source_read_budget`/
    `invalid_location_rows`) 及各自解读、`location_rows_accessed`、
    `invalid_location_rows_skipped`、`locations_returned`、
    `has_more_location_rows`；work 显示 algorithm、accessed/candidate/
    invalid/returned/has_more/line_indexes_built/
    line_index_bytes_scanned/sqlite_vm_steps 与 `output_bytes`（明确为
    compact core JSON UTF-8 字节，不是 HTTP body bytes），并显示 options
    回显 `location_limit`/`max_output_bytes`/`max_source_read_bytes`。
- 错误/未知状态严格区分：
  - 404 `not_found`：`.symbol-details-not-found`，明确未知 handle，不按名称或
    CURRENT fallback；
  - 409 `snapshot_mismatch`（含 200 响应 pin 不符）：`.symbol-details-snapshot-mismatch`，
    明确 no fallback to current snapshot、保留候选列表；
  - 其它 typed 后端失败（如 500 `symbol_details_output_byte_budget_too_small`、
    503 `busy`）：`.symbol-details-typed-error` 保留真实 status/code/message；
  - 本地结构/身份不符：`.symbol-details-response-mismatch` 不渲染任何成功
    字段；capability 缺失：`.symbol-details-unavailable` 零请求。
- 不改变原 `#105` location 选择/文件打开及 raw role 展示；关闭/details 请求
  不会取消或污染在途 location 请求，反之亦然。

## 测试与已知限制

- `web/tests/web-symbol-details.spec.ts`（hermetic，`npm run test:ui`）覆盖：
  prefix/substring/qualified 显式 Details 操作与精确一次 GET、原地点流程与
  Tab 快速导航回归、三态、四种 partial reason 的真实 rendered 文本、
  nullable/同坐标不同 role-origin 不合并/Unicode CRLF UTF-8 byte column
  标签、404/409/typed 500/503/错误 identity/错误 pin/闭集结构不符/capability
  缺失/非安全整数零请求、四条 #286 同型 work/partial 守恒负控（零访问仍
  returned、accessed 无归因 partial=null、returned+invalid>accessed、以及
  invalid_location_rows 在 accessed=20/candidate=21/returned=1/invalid=19/
  has_more=true 时仍声称 window completed）均单 GET 且无成功 DOM、与最后一条
  同型但 reason=location_limit/has_more=true 的邻近合法正控、合法
  Unicode/nullable output_byte_budget partial 正控与按字段顺序实际重算的
  compact core bytes、延迟 A→B 乱序/重复 pending/关闭/切搜索/
  Back/迟到错误、900x600 键盘焦点与面板不裁切。
- `web/tests/web-symbol-details-real.e2e.ts`（真实临时 Git A/B + 真实提交的
  `tools/scip-fixture-java` SCIP 产物按固定 project_root 严格导入两个
  `producer-*` origins + 真实 L1 + SQLite 注入 >20 locations 有界夹具，
  `xref serve` loopback TCP + Chromium，由 `playwright.real.config.ts` 的
  CI package job 执行）覆盖：已选 SCIP 两 origins handle 面板逐字段对拍
  直连 #286 JSON、固定 pin 一次 GET、真实 L1 handle、真实 21→20
  `location_limit` partial 限制与 reason/work/accessed/无总数文案展示、
  generation A/B 计数隔离、旧 pin URL 零 details 请求、dirty live worktree
  不进入面板/原文件导航，以及原 `.hit` 选择/文件打开/Back 继续工作。
- 已知限制：仅 Web 只读展示已选符号 details；不支持任意名称 query、不发送
  options/自动分页/跨代 fallback；不实现全 Web i64 parser 迁移（非安全整数
  symbol id 本地拒绝而非舍入）；不实现 location 行到源码精确 UTF-16
  selection 的新跳转；不证明跨 mount/全仓/graph/关系推断。
