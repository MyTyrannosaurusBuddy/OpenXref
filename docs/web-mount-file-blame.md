# Web 固定多仓快照挂载文件行归属面板（Mount blame，#287）

本文件说明 Web 对既有显式 opt-in `GET /api/v1/file/mount-blame`（#281/#283/#285）
的最小只读消费。它是 `docs/api-v1.md` §4.9 与 `docs/mount-file-blame.md` 的 UI
补充：不新增后端 API、不修改生产 HTTP/CLI/index 格式、授权映射、retained/
context/MCP、跨挂载 diff、全树索引或 #286 符号详情 UI；也不改变普通单仓
`File blame`、`File history`、分页、permalink 或快捷键/焦点行为。

## Capability discovery（严格独立授权）

- 文件栏 `#filebar` 在固定文件视图显示常驻 `Mount blame` 入口
  （`.mount-blame-open`），用于发现/解释“未配置或不可用”状态，不按
  capability 或 catalog 结果隐藏。
- Mount blame 面板只在 capabilities **同时**满足以下两项时才允许请求：
  1. `features.mount_file_blame === true`；
  2. `endpoints` 数组包含 `/api/v1/file/mount-blame`。
- 默认/未显式注册路由的服务器不宣称该 feature/endpoint；仅注册
  `--mount-history-root`（history-only）不会启用、授权或暗示 Mount blame；
  仅注册 `--mount-blame-root`（blame-only）即可使用 Mount blame 且不需要
  `mount_file_history`；两者同时启用时各自 root 列表独立，同一 mount 必须在
  两个列表都显式授权才同时拥有两个入口（capabilities 计数仍为默认 37
  endpoints / 35 features / 76 limits；blame-only 或 history-only 为 38/36/76；
  两者为 39/37/76）。
- 缺失/不成对时点击入口显示 `.mount-blame-not-configured`
  （`data-error-kind=authorization_not_configured`，
  `data-error-code=mount_file_blame_not_configured`，消息包含具体 issue，如
  `features.mount_file_blame_not_advertised` 或 `endpoints_missing_mount_blame`），
  **零** mount-blame 请求、**零**单仓 `/api/v1/file/blame` 请求，文件保持可读。

## 打开前 provenance/catalog gate（fail closed，零请求）

面板首先检查 capabilities；未同时声明独立 blame 授权时不读取 workspace
catalog、不发送任何请求。已授权时异步读取当前固定 pin 的既有
`GET /api/v1/workspace?snapshot_id=<pin>` 并复用 #279 的严格 mounted catalog
校验（literal pin/generation、canonical workspace-relative mounts、selection 若
存在必须一致），随后仅在以下条件全部成立时构造有界范围表单并准备请求：

1. capabilities 同时声明 `features.mount_file_blame === true` 与
   `/api/v1/file/mount-blame` 端点；
2. workspace catalog 为已核实的 `mounted` catalog（`single-repo`/legacy、
   unknown、unavailable、malformed、不支持/网关错误等 catalog 都拒绝）；
3. catalog mounts 无重复、嵌套或前缀重叠（与 #261/#281 后端
   `ws_mounts_overlap` 同口径的 segment-boundary 检查）；有歧义时在 Web 本地
   fail closed 为 `ambiguous_mount_ownership`，不发送 blame 请求；
4. 当前 literal workspace path 按最长 segment-boundary mount 归属**唯一**命中
   一个已验证 mount（`a` 不会误匹配 `a2/...` 或 `atools/...`）；
5. 该 mount 的 project 名为非空、非绝对路径形态/盘符前缀、无控制字符的合法
   manifest project；不按名称猜测，也不读取/猜测 host root；
6. 该 mount 通过 #190/#192/#255/#279 的严格 clean Git captured provenance 校验
   （扁平 `revision_status=clean`、完整小写 40/64 位 `revision`、
   `observed_head=revision`、`dirty=false`、reason 与嵌套 `source_revision.reason`
   一致、`files` 与 capture 计数一致；嵌套 source 为闭集
   `schema_version=1, kind=git, status=clean`、capture 16 字段完整且无
   modified/untracked/worktree dirty、捕获前后 HEAD 稳定、fingerprint 合法），
   并得到实际 clean recorded commit；dirty/unknown/缺失/冲突/无记录 commit 均
   拒绝；
7. 完整 workspace path 与 mount 后缀 `repo_relative_path` 均为规范化 literal
   相对路径（非空、无 NUL/控制字符、无反斜杠、非绝对、无空/`.`/`..` segment、
   <=4096 UTF-8 bytes），且 `workspace_path === mount + '/' + repo_relative_path`。

任一条件不满足时显示 `.mount-blame-provenance-unavailable`
（`data-error-kind=provenance_unconfirmed`，
`data-error-code=mount_blame_provenance_unconfirmed`，`data-detail-code` 区分
`workspace_catalog_unverified`、`workspace_not_mounted`、
`ambiguous_mount_ownership`、`no_mount_owner`、`mount_project_unconfirmed`、
`catalog_commit_unconfirmed`、`invalid_workspace_path`、
`path_not_file_under_mount`、`provenance_failed` 等），**不发送**任何
mount-blame 请求，也不回退到单仓 `/api/v1/file/blame` 或任何 history 路由；
文件视图/编辑器/URL 保持可读、不变。

## 有界行范围选择与请求契约

- 面板标题 `Mount file blame`，有 `Close` 按钮（`.mount-blame-close`）和表单
  `.mount-blame-form`；表单包含原生 Start line / End line 文本输入
  （`.mount-blame-start` / `.mount-blame-end`，带 label/`aria-label`）与提交
  按钮（`.mount-blame-submit`），Enter 可提交；当前加载窗口、文件总行数、
  `max_lines=200`、固定 `max_output_bytes=262144` / `timeout_ms=5000` 及
  “no full-file scan or pagination” 在 hint 中明示。
- 默认范围取当前 #283 固定 pin 文件响应已加载的窗口起点到
  `min(loadedEnd, totalLines, start + 199)`，最多 200 行；不会默认请求整个大
  文件，也不会自动分页/加载更多。用户显式输入的合法范围被限制为：
  正整数十进制（拒绝负数、小数、指数、空白/空值）、`start <= end`、
  `1..=verifiedBlameMaxLine`、跨度 `<=200`。`verifiedBlameMaxLine` 是已证
  Git blame 物理行上限：文件 API 的 `total_lines` 来自 `content.split('\n')`，
  当已加载窗口到达文件末尾（`end_line == total_lines`）时，若最后一个 split
  项是空字符串则它是最终 LF 的 synthetic trailing empty，不计入 Git 行
  （如 250 条 LF 结尾行的 `total_lines=251` 但上限为 250；空文件
  `total_lines=1`/`lines=[""]` 上限为 0），无末尾 LF（含 CRLF）的非空末行仍
  是真实物理行并允许。若大文件的终末窗口尚未加载，不能猜 `total_lines`
  是 synthetic empty 还是真实无 LF 末行：只允许已证的 `1..=total_lines-1`
  物理行范围（保留非末尾合法手工范围），`total_lines` 那行本地拒绝；不额外
  发文件/blame 请求。超过上限（如 251..251、250..251）本地显示
  `.mount-blame-range-error`（`data-error-code=mount_blame_invalid_range`，
  `data-detail-code=invalid|out_of_range|order|too_large|out_of_bounds`），
  清空旧结果并**不发送**请求。
- 只有一个请求形状：`GET /api/v1/file/mount-blame`，query 恰好为
  `snapshot_id`、`path`、`start_line`、`end_line` 四项（无 body、无重试、无
  自动重发、无 cursor/limit/offset）。`path` 是完整 workspace-relative
  `mount + '/' + repo_relative_path`，四个值均只做一次 `encodeURIComponent`
  （空格 `%20`、字面 `+` `%2B`、字面 `%2B` `%252B`、Unicode UTF-8 一次编码；
  不做 trim/归一化/“+”当空格）；绝不发送 `mount`/`repo_relative_path`/`root`/
  `project`/`commit`/`revision`/`limit`/`max_lines`/`max_output_bytes`/
  `timeout_ms`/`cursor` 等额外参数，也不暴露本地绝对路径。
- 同一面板已打开/加载中时重复点击入口不会重发请求；同一范围请求尚未完成时
  重复提交同一范围被忽略；切换到另一个合法范围会递增独立请求序列并丢弃旧
  响应。失败状态不提供自动重试或隐式回退。

## 响应严格验证（先 proof 再显示）

收到 2xx 后先在本地验证完整 19 字段闭集响应；任何缺字段/多字段/类型或语义
不可能都被拒绝为 `.mount-blame-provenance-unavailable`（不显示任何行或部分
成功态）：

- 顶层字段集合严格等于 `snapshot_id, mount, project_name, recorded_commit,
  workspace_path, repo_relative_path, start_line, end_line, max_lines,
  max_output_bytes, timeout_ms, lines, output_bytes, complete, truncated,
  shallow, moves_copies_followed, attribution_note, incomplete_reasons`；
- `snapshot_id` 等于当前固定 pin；`mount` 是 canonical mount 且等于已验证的
  最长归属 mount；`project_name` 等于该 mount 已验证 project 且非绝对/控制形
  态；`recorded_commit` 是完整小写 40/64 hex OID 且等于 catalog 中该 mount 的
  clean recorded commit（同 project 名/同 OID 的其它 mount 不能混淆）；
  `workspace_path` 等于请求 literal 路径；`repo_relative_path` 等于该 mount 下
  精确后缀且两者拼接等于 `workspace_path`；`start_line`/`end_line` 等于本次
  请求范围；
- `max_lines=200`、`max_output_bytes=262144`、`timeout_ms=5000`、
  `moves_copies_followed=false`、`attribution_note` 等于固定生产文案（含
  `no -M/-C` 与 `source_path` 语义说明）；
- `lines` 最多 200 条且不超过请求行数；每行严格四字段
  `line_number, commit, source_path, original_line`；`line_number` 从
  `start_line` 连续递增且不超过 `end_line`；`commit` 为完整小写 40/64 hex
  OID；`source_path` 为不透明字符串，原样保留 Git porcelain filename；
  `original_line` 为正整数；非 truncated 响应必须恰好覆盖完整请求范围，只有
  truncated（output/timeout）才允许 0..请求行数的连续完整记录前缀；
- `complete/truncated/shallow` 必须为布尔且与 `incomplete_reasons` 精确耦合：
  reasons 唯一、只允许 `output_byte_limit_reached, timeout_reached,
  shallow_repository` 且按生产 push 顺序；`complete` 当且仅当 reasons 为空；
  `truncated` 当且仅当包含 output 或 timeout reason；`shallow` 当且仅当包含
  `shallow_repository`（所以 shallow-only 是 `complete=false, truncated=false`，
  且仍返回完整非 truncated 范围）；
- `output_bytes` 为 0..=262144 的安全整数，至少不小于已返回完整记录保守下界
  `sum(len(commit)+len(str(original_line))+len(str(line_number))+15)`；无
  timeout 的 `output_byte_limit_reached` 要求 `output_bytes=262144`，与
  timeout 组合时只允许 `{0, 262144}`；仅 `output_bytes=262144` 本身不强制
  output reason（EOF 恰好到上限合法）。

`lines` 行中的 `source_path` 是该授权 mount 仓库内 Git porcelain 给出的原
filename（例如 rename 追踪到的旧路径 `src/old name.c`），绝不加上 workspace
mount 前缀、不猜/改写成请求的新路径，也不伪造跨挂载 permalink、新版本链接或
可点击跳转。

## 显示状态

- 成功主体 `.mount-blame-body` 显示：mount、project、recorded commit、pin、
  workspace path、mount、repo-relative path、请求范围/返回行数/固定预算与
  “no full-file scan or pagination” 说明、固定 attribution note。
- 每行 `.mount-blame-line` 带 `data-line-number`、`data-commit`、
  `data-source-path`、`data-original-line`，显示原始行号（连续请求区间内的
  snapshot 行号）、完整 raw OID、原样 porcelain `source_path`、原始
  `original_line`；行内没有 `<a>`/`<button>` 或跳转。存在 `source_path` 与
  `repo_relative_path` 不同的 rename 证据时显示
  `.mount-blame-rename-note`，说明该旧路径是原始 porcelain 证据、不重写为
  workspace path。
- `complete=true` 显示 `.mount-blame-complete`（明确 “Complete within the
  returned bounds (N lines)”）；任一 reasons/truncated/shallow 都只显示
  `.mount-blame-partial`：`data-complete=false`、`data-truncated`、
  `data-shallow`、`data-incomplete-reasons`，并区分
  `.mount-blame-partial-cap`（output/time 限额截断）、
  `.mount-blame-partial-shallow`（shallow clone 不完整）、
  `.mount-blame-partial-other`；partial 绝不显示 complete 标签，也不出现
  Load more/next/自动分页。`complete=false` 且零行显示
  `.mount-blame-empty-partial`（明确 “不是完整 blame 结果”），仅
  `complete=true` 且零行才显示 `.mount-blame-empty`。
- 非 2xx/非 JSON/HTML SPA fallback 与 typed server error 分离：
  - `.mount-blame-html-fallback`（`data-error-kind=html_fallback`，
    `data-error-code=mount_blame_html_fallback`，`data-http-status` 记录实际
    200/404 等），只把 JSON typed envelope 当 typed error；不把 HTML 当成功。
  - `.mount-blame-typed-error` 保留 server `data-error-code` 与
    `data-http-status`（`snapshot_mismatch` 另带
    `.mount-blame-snapshot-mismatch`，文案明确不回退当前 snapshot 或单仓
    blame）；`mount_file_authorization_unavailable`、
    `history_repository_unsupported`、`mount_file_provenance_unavailable`、
    `mount_file_uncaptured`、`not_found`、`history_object_missing`、
    sanitized `500`/`503` 等均按 server 返回的净化错误消息显示。
  - 网络失败显示 `.mount-blame-typed-error`（`data-error-kind=request_failed`，
    `data-error-code=network_error`）。
- 所有错误/空白/partial 状态都保持文件可读、编辑器与文件栏可用、URL/history
  不变；任何 mount-blame 路径都不会调用 `/api/v1/file/blame` 或
  `/api/v1/file/history` 作为回退。

## 竞态、生命周期与既有 UI 回归

- Mount blame 使用独立状态与 token/requestSeq（不复用单仓 `fileBlamePanel`
  状态）：每次响应和渲染检查 panel state 仍为当前、token 匹配、viewEpoch/
  detailEpoch 匹配、currentPath/snapshotId/currentFilePin 匹配、面板仍连接，
  并校验响应 echo 的 pin/mount/project/commit/path/range；因此迟到 A 响应不
  会覆盖切换到文件 B（包括同名不同 mount）或同一文件的新范围/新请求。
- 关闭面板、切换文件、目录导航、Back/Forward、pin/generation 变化、打开
  单仓 File blame / File history / Mount history / File diff / xref/include
  都会使旧 mount-blame 状态失效；迟到响应不会复活旧面板或发旧目标请求。
  Mount blame 与单仓 blame/history/mount-history/diff 面板互斥，打开
  mount-blame 会先关闭其它面板；关闭 mount-blame 只清空右侧面板与状态，
  不修改 URL、不破坏编辑器或文件栏。
- 单仓 `File blame`（`GET /api/v1/file/blame`）、`File history`（含分页和
  #255 版本验证）、`Mount history`、`File diff`、Copy permalink、键盘/焦点
  测试保持原有行为；Mount blame 没有新增全局快捷键或劫持编辑器按键。

## 限制

- 只消费显式 opt-in loopback/嵌入方授权的固定快照 clean captured Git mount；
  不自动开启/扩大授权，不改 CLI loopback/授权边界，不改 MCP/retained/context。
- 不支持跨挂载 moves/copies、跨仓 committer 归属、未捕获/二进制/非 UTF-8
  文件、dirty/live HEAD/未捕获版本、任意 revision 跳转或全量 blame 缓存；仅
  默认 Git blame 语义（不用 `-M`/`-C`），`source_path` 原样保留。
- 仅单次有界请求：无多仓分页、自动加载、自动重试、整文件扫描、timeout/预算
  覆盖或跨挂载 diff/blame 聚合。后端拒绝嵌套/重叠/歧义 mount；Web 在请求前
  本地以最长 segment-boundary + catalog 歧义检查 fail closed（零请求）。
- 未验证/不声明 Windows/macOS 官方 Repo split layout、AOSP 全树、Soong、
  部署或 Repo+shallow/promisor/缺对象组合；真实 e2e 使用公开临时合成 Git
  fixtures 和真实 loopback TCP/Chromium。

## 测试与复现

- hermetic：`web/tests/web-mount-blame.spec.ts`（10 项，`npm run test:ui`）覆盖
  配置/未配置/history-only/blame-only 独立性、最长 segment-boundary 归属
  （`a` 不匹配 `a2`/`atools`）、同名不同 mount、精确 pin/path/range 请求与
  单次 URL 编码（Unicode/空格/`+`/`%2B`）、默认 200 行上限与显式范围边界
  （`invalid/out_of_range/order/too_large/out_of_bounds`）、末尾 synthetic
  empty/真实空文件 0 行/无末尾 LF 末行/未加载终末窗口时最后一行本地零请求
  拒绝与非末尾物理行保留、非法/未知/脏/无记录/
  歧义重叠/重复 mount/不支持 catalog/非法 project/无 owner 等 gate 零请求、
  partial/shallow/truncated/empty-partial/complete 与 rename 原文证据、HTML
  fallback 与 typed 409/404/500/503、19 字段 malformed/mismatch 拒绝、迟到
  响应/文件切换/关闭/Back-Forward/stale workspace/范围竞态/重复点击、单仓
  File blame/File history 与面板互斥回归。
- 真实 Git/TCP/Chromium：`web/tests/web-mount-blame-real.e2e.ts`（4 项，
  `playwright.real.config.ts` / CI package job）启动真实
  `xref serve --mount-blame-root` loopback 服务器，构建临时多 mount Git
  fixtures（同名不同 commit 的 `a`/`a2`、rename 旧路径、CRLF 无末尾换行、
  Unicode/空格/字面 `+`/`%2B` mount+path、250 行 K 控制（LF 结尾
  `total_lines=251` 的 251..251/250..251 本地零请求拒绝、真实物理末行
  250..250 与 51..250 oracle 对拍、CRLF 无末尾 LF 末行 3..3 正控）、超长 commit subject
  触发真实 `output_byte_limit_reached` partial、真实 `.git/shallow` shallow、
  promisor/unsupported typed 409、dirty generation C、固定 A/B pin 与 live C
  dirty 隔离），用独立 raw `git blame --line-porcelain` oracle 逐行对拍
  commit/source_path/original_line/line_number；另覆盖 default/history-only/
  blame-only（38/36/76）/both（39/37/76）与不同 mount 授权、default 真实静态 HTML
  fallback 与 browser 转发的真实 HTML fallback、unsupported/dirty/old-pin
  真实 409 净化响应、12 类真实 200 malformed/mismatch 响应拒绝，以及真实
  TCP 延迟下的重复点击/文件切换/关闭/同名不同 mount/同文件范围竞态和请求
  审计（仅四项 query、无 root/额外参数、无单仓 blame 回退）。
- 既有回归：`web/tests/file-blame-real.e2e.ts`、`web-mount-history.spec.ts`、
  `web-mount-history-real.e2e.ts` 与 `xref-nav.spec.ts` 的单仓 blame/history/
  permalink/键盘焦点用例保持通过。

```powershell
cd web
npm run build:openxref
npx playwright test tests/web-mount-blame.spec.ts
npm run build
$env:XREF_BIN = (Resolve-Path '..\target\debug\xref.exe').Path
npx playwright test -c playwright.real.config.ts tests/web-mount-blame-real.e2e.ts
```
