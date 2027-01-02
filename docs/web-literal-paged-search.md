# Web 固定快照显式 Literal (paged) 搜索（#317）

#317 在 Web 增加显式独立搜索模式 **Literal (paged)**（select value
`literal-paged`，URL deep link 也接受 `mode=literal` 并规范化为该模式，
不会静默回落 Full）。该 option 追加在既有 select 末尾，不改变既有
Full→Definition→Symbol 等键盘方向键顺序与旧模式行为。它只薄消费已验收的
#315 HTTP `GET /api/v1/search/literal` 与 #314 可恢复页；不改库、HTTP、
CLI/MCP/context、retained router、mount selector、旧 Full/其他模式或
`INDEX_FORMAT=22`。

## 显式模式与能力门控

- `#search-mode-literal-paged` 仅当真实 `/api/v1/capabilities` 同时满足以下
  闭集条件时显示启用：
  - `features.literal_fulltext_cursor === true`；
  - `endpoints` 包含 `/api/v1/search/literal`；
  - 顶层 detail `literal_fulltext_cursor` 为闭集 15 字段且精确匹配
    `enabled=true`、`endpoint='/api/v1/search/literal'`、
    `http_only_opt_in=true`、`retained_router_supported=false`、
    `limit_default=100`、`limit_max=200`、`literal_max_bytes=4096`、
    `cursor_max_bytes=4096`、`cursor_version=1`、`response_bytes_max=2097152`、
    `budgets_caller_adjustable=false`、七项固定 #314 budgets、三个有序
    outcomes、五个有序 cursor_binding 与非空 limitation。
- 旧服务缺 feature/endpoint/detail、detail 畸形/不支持、capabilities 5xx/网络
  错误等均显示显式 `.literal-paged-unavailable`（`role=alert`，带
  `data-capability-issue`）并零 literal/旧 search 请求；绝不降级为 Full、旧
  `/api/v1/search`、空结果或另一个 snapshot。其他旧模式仍可正常使用。
- 能力只在既有 capability discovery 读取，不做每次搜索 preflight；没有自动
  重试、自动续页、自动换 pin、自动模式切换或 offset 兼容回退。

## 请求与分页

- 显式独立模式，默认不改变 Full；Full 仍发旧
  `GET /api/v1/search?q=...&limit=100&offset=...&snapshot_id=...`（显式
  mount 时沿用 #275/#313 scope 形状与 offset Load more）。
- 有页大小控件 `#literal-page-limit`（默认 100，严格整数 1..200，不 clamp；
  空、0、201、小数、非数字等本地显式错误零 GET）。提交时发送：
  - 首屏仅一次 `GET /api/v1/search/literal?snapshot_id=<explicit pin>&q=<raw q>&limit=<1..200>`，
    无 `cursor`；省略/原始 q 不 trim、不归一化、不折叠大小写，单 legacy
    substring/phrase 语义由后端解析并 typed reject；每个值由既有 `qs`/
    `encodeURIComponent` 只编码一次。
  - 后续仅在用户显式激活原生 `Next page` 按钮（点击或键盘 Enter/Space）时，
    同 pin / 同已提交 raw q / 同 limit 原样带服务端 `next_cursor` 一次：
    `...&cursor=<opaque token>`；每次恰一 GET，URL 编码一次。
  - 不下发 `mount`、`offset`、`scope_evidence`、预算/额外查询键，不自动分页，
    不自动重试，不换 pin，不降级旧 search，不在本地解析/重算 opaque cursor。
- cursor 只保存在内存 JS 状态，不进入 URL、history、DOM 文本/属性或日志；
  URL 仅记录 `mode=literal-paged`、`q` 与显式 `snapshot_id`。刷新/在应用内
  Back/Forward/打开结果再 Back 时，以同一显式 pin/query 重新发首屏（无 cursor），
  不切 CURRENT、不改旧模式/scope。
- **URL/历史恢复必须带显式 pin**：仅在 `mode=literal-paged` 的 URL/历史恢复
  路径，缺失 `snapshot_id` 或显式空 `snapshot_id=` 不会自动绑定 loaded/
  CURRENT；显示 `.literal-paged-pin-required`（`role=alert`，
  `data-pin-reason=missing|empty`）且零 literal/旧 search GET；Enter/刷新/
  Back/Forward 均保持该提示。提供唯一显式动作 `.literal-paged-use-loaded-pin`
  （用户主动选择 loaded snapshot），点击后才写入 exact `snapshot_id` 并发一次
  首屏（若 URL 还带 mount，则先写入 pin 并保持 mount 阻断，仍零 literal GET）。
  旧 pin 对照仍走既有 pinned-unavailable 零请求；从正常欢迎页手动选择
  Literal (paged) 新建查询的合法捕获 loaded pin 行为不受影响，旧模式也不变。
- 同请求重放合法：显式失败后手动重试同一 cursor 或合法同请求返回同一已前进
  `next_cursor` 均可接受；但响应 `next_cursor` 与本次输入 cursor 原始字节相同
  （未前进回显）或等于更早已成功消费的输入 cursor（循环）时 fail-closed
  拒绝为本地 typed 502 `literal_paged_response_mismatch`，旧页保留、不循环。

## Mount scope 约束

Literal (paged) 始终针对全固定快照检索，不支持 mount scope。若当前存在 Full
的 `selectedMount`；`pendingMountScope`；或 `unresolvedMountScope`，提交时零
literal/旧 search GET，显示 `.literal-paged-mount-block`（`role=alert`，带
`data-mount-state` / `data-requested-mount` / `data-requested-pin`），明确要求
先显式清除已选 mount 或取消 pending/unresolved scope。Full 的 scope 意图保留
（切回 Full 仍按原验证/提示恢复），不静默扩大/缩小搜索、不把无 scope 结果冒充
scoped。唯一继续动作是显式 `.literal-paged-mount-clear`（"Clear Full mount
scope and search full snapshot"），点击后才清除 scope 并发一次全快照首屏。
**Literal URL 恢复携带 `mount`（合法/未知/空值 `mount=`）也在发任何 search GET
前建立同一 pending/unresolved Full scope 生命周期**：fresh load/刷新/Back/
Forward 先显示 mount block 且零 literal/旧 search GET；pending 验证成功后保持
verified scope block，未知/空/不可用 catalog 转为 unresolved block；显式 Clear
后才发同一 pin/q 单次首屏。切回 Full 时，已验证 mount 恢复 scoped Full 搜索（含
`scope_evidence=1`），pending 在验证完成后恢复 scoped Full（或验证失败转 Full
unresolved 提示），unresolved/空值转 Full unresolved 提示并保留未清除 scope；
不会把 URL mount 直接当成已授权 `selectedMount`，也不改变其他模式。

## 响应校验与状态语义

纯模块 `web/src/literalPagedSearch.ts` 对 200 响应做 fail-closed 校验，不重做
后端匹配器、不宣称 opaque token 授权/内容匹配/全局完整性：

- 闭集 14 字段；snapshot_id 为安全 generation 组件且等于请求 pin（错误 pin 为
  typed snapshot mismatch，不换 pin）；literal 为非空 UTF-8 `<=4096` bytes；
  pattern_kind/case_sensitive 类型/枚举；limit 1..200 且等于请求 limit；
  continuation 等于请求是否带 cursor；outcome 三态；
  next_cursor null 或规范 `lsf1` token 形状（pin hex 匹配 snapshot、64 hex
  hash/checksum、kind/case 绑定、canonical u64 四位置且严格前进）；continuable
  恰等于 next_cursor 非空。
- 闭集 9 字段 hits：path 非空 UTF-8、kind=`match`、text UTF-8、u32 范围、
  `start_byte < end_byte`、line/col >=1、highlight 同 null 或同整数且
  `0 <= start < end <= snippet UTF-16 units`；按 path UTF-8 字节序、同文件
  byte range 非重叠；不校验/重算内容是否匹配（后端权威）。
- 固定闭集 8 字段 coordinates 精确匹配：byte 单位 `utf8_bytes`/base 0/
  half_open，line base 1，column 单位 `utf8_bytes`/base 1，highlight 单位
  `utf16_code_units`/base 0。
- outcome/global_no_match/cursor/budget 耦合：仅 `continuation=false &&
  outcome=exhausted && hits=[]` 时 `global_no_match=true`；空 continuation
  exhausted 尾页 false；budget_exhausted 必须带 reason，有命中必须带 cursor，
  零命中必须无 cursor；exhausted 必须无 cursor/reason；has_more 必须恰 limit
  条、有 cursor、无 reason。
- 闭集 23 字段 work：固定 algorithm/cursor_version/limit、bools、
  `candidate_planner_runs=1`、`entries_returned=position_conversions=hits.len`、
  `recomputed_previous_page_hits=0`、非负整数/单调计数不变量、固定 #314 七项
  per-page 上限、`work.budget_exhausted_kind == budget_exhausted_reason`（非
  budget_exhausted 时为 null）。

UI 使用有界页替换（只保留当前页最多 `limit<=200` 条命中 DOM，不累计前页行/
命中对象），meta 显示页号、当前页命中数、手工续页累计 returned 数量并明确
"(not a total)"，不虚构总数：

- 首屏 `exhausted` + 零命中且 `global_no_match=true`：`.literal-paged-empty`
  明确为唯一全局无匹配。
- 空 `exhausted` 续页：`.literal-paged-tail-empty` 仅说明该 cursor 之后尾部
  结束，明确不宣称全局无匹配。
- `budget_exhausted` 有命中 + cursor：`.literal-paged-partial` 保留 reason、
  说明非完整结果/总数，提供手动 `Next page`。
- 零命中 `budget_exhausted` 无 cursor：`.literal-paged-budget-zero` 明确
  reason、非无匹配、终止且不得循环重试同一请求/cursor，不提供 Next。
- `has_more` / partial 下一页：原生键盘可访问 `.literal-paged-more`（loading
  时 `aria-busy`/`aria-disabled` 保留焦点防重复触发）；失败保留已显示页与
  next cursor，显示 `.literal-paged-next-error` 与 manual `Retry next page`，
  不自动重试；409/pin 不可用时标记 `Reload required` 且后续零旧 pin 请求；
  终末/空尾/预算零命中移除按钮并把焦点交给状态（仅当按钮拥有焦点，不抢用户
  已移动焦点）。
- 命中行 `.literal-paged-hit`（也属 `.hit`，共享 Arrow/Home/End/Enter/Escape
  键盘流）用 `highlight_start/highlight_end` 作为 0-based half-open **UTF-16
  code units** 渲染 `<mark>`；`col` 作为 1-based **UTF-8 byte column** 仅作
  事实展示/`data-byte-col`/aria 描述，**不**传给 `openFile` 的 UTF-16 char。
  点击/键盘打开固定响应 pin 的文件并定位 1-based line（URL 仅带
  `path/line/snapshot_id`，不带由 byte col 误算的 `char`）。
- 已提交查询身份（query/pin/limit/mode/epoch/searchSeq/session/scope）不符、
  q 输入变化、limit 变化、模式变化、文件/目录/历史导航或 scope 变化都立即
  使旧 session 失效并移除/停用 Next 控件（若焦点在按钮上移交明确 inactive
  状态），延迟首屏/续页/错误响应不再提交；旧页保持可见时明确 inactive，不把
  旧页冒充新页。

## 测试与复现

- `web/tests/web-literal-paged.spec.ts`（19 tests，hermetic）：纯 validator
  正反闭集/坐标/顺序/高亮/outcome/cursor/work 矩阵；capability 解析与旧服务/
  错误响应 unavailable 零 GET；显式 `mode=literal-paged` 与 `mode=literal`
  别名不回落 Full；raw q/limit once-encode、pin/URL/行点击与旧 Full 回归；
  手动 Next 页替换/重试同 cursor/重复 input cursor 拒绝/终末焦点；首屏全局
  无匹配 vs 空续页 vs budget partial vs 零命中 budget；selected/unresolved/
  pending mount 零 GET 与显式清除；本地 limit 非法/pinned old unavailable
  零 GET；stale 首屏/续页与 q/limit/mode 编辑；旧/畸形/legacy shape/wrong pin
  错误保留旧页或显式错误零 fallback；键盘 Arrow/Enter 打开固定行与旧 Full
  offset 分页；Literal URL 恢复带 verified/unknown/empty mount 零 search GET、
  refresh/Back/Full 恢复 scope、pending 切 Full 恢复 scoped Full、显式 Clear
  单次首屏；missing/empty `snapshot_id` 明确 pin prompt、Enter/刷新/Back/
  Forward 不可绕过、显式 loaded 动作一次 GET、old pin 零 GET、missing pin+
  mount 保留 mount 阻断。
- `web/tests/web-literal-paged-real.e2e.ts`（5 tests，真实匿名 Git A/B +
  actual TCP `xref serve` + Chromium，raw `git show` blob oracle）：
  - 单文件 1,250 命中（`dense_needle`）limit=200 连续手工键盘遍历 7 页，
    每页 14 字段/命中逐字段与 raw blob oracle 对拍（含 byte offset/col/UTF-16
    highlight）、有界 DOM、`Next page` 焦点、终末焦点、行打开固定 A pin line/
    Back 首屏无 cursor；
  - Unicode Kelvin U+212A/长 s U+017F/emoji/CJK/CRLF、literal `+`/`%`
    (`%2B`/`%25` once)、NFC/NFD 各只命中对应形式、phrase query、固定 A/B
    pin（B server 上 A pin 显式 unavailable 零 literal GET；B 服务自身 B 内容）、
    dirty live 修改不泄漏、刷新保留 mode/q/snapshot 且无 cursor、行打开/Back/
    Forward 固定 pin；
  - 全局 `needle` 12,258 命中 limit=200 连续手工遍历 62 页，每页逐字段与独立
    raw blob oracle 对拍，深页/终末/累计 returned 与有界 DOM；
  - 真实单仓 unresolved mount 阻止零 literal GET、显式清除后一次真实 GET；
    受控去掉 capability 的旧服务语义显示 unavailable 且零 literal/legacy
    GET，旧 Full 仍可用。
  - 真实匿名 Git 多 mount 固定快照 + 真实 TCP/Chromium：缺 `snapshot_id`
    Literal URL 显式 pin prompt 零 GET、Enter/刷新不可绕过、显式 loaded 动作
    写入 exact pin 并一次 GET、Back/Forward 保持零绕过；带 verified mount 的
    Literal URL fresh/刷新/Back 零 literal/legacy search GET、切回 Full 恢复
    真实 scoped Full（`mount=m1&scope_evidence=1`）、显式 Clear 后一次真实
    unscoped literal GET。
- 不同部署 base：hermetic 用 `/openxref/` 构建（断言请求实际路径
  `/openxref/api/v1/search/literal`），`npm run test:build-base` 覆盖 `/`、
  `/openxref/` 与 `/openxref/xnu/`；real e2e 用 root `/` 构建。
- 示例命令：

```sh
cd web
npm run test:build-base
npm run test:ui
XREF_BIN=/path/to/xref npx playwright test -c playwright.real.config.ts \
  web-literal-paged-real.e2e.ts
```

限制：本切片仅 normal loaded-snapshot 显式单字面 substring/phrase 手工续页；
不自动续页、不支持 mount/AST/其它 grammar/retained/CLI/MCP/context；预算
partial/zero-hit 使用受控模拟并明确标注，不宣称全树/Android17 性能。
