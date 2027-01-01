# 固定快照 mount-owned 全文检索（#272 库层 API / #273 HTTP selector / #275 Web 薄 UI / #309 opt-in scope 证据 / #311 context item 显式 mount / #313 Web scope 证据）

同系列 #278 的固定快照 mount-owned 精确 basename Top-K 库层入口见
[`mount-owned-basename-top-k.md`](mount-owned-basename-top-k.md)。#309 仅给既有
HTTP `GET /api/v1/search` 增加显式 `scope_evidence=1` opt-in 闭集 9 字段响应
证据（`mount` 来自 evaluator-resolved canonical catalog scope）；未 opt-in
的默认/#273/#275 请求与 8 字段响应完全不变，增加库层
`search_in_mount_with_checkpoint_and_budget_and_scope` 只返回同一 outcome 与
resolved mount，无额外扫描/读取。

本切片为已加载的 immutable 固定快照增加**显式精确 mount selector 的全文本检索库层
API**，复用现有 `Searcher` evaluator。库层 API 本身不改变默认搜索/CLI/MCP/Web，
不增加 query-language `repo:`，不改索引格式，不做跨项目 federation、热切换、GC、
生产配置或授权扩展；也不宣称性能加速或全树（完整 repo manifest 方言 / AOSP 全量）
支持。#273 仅将该库层 evaluator 接入既有 `GET /api/v1/search` 的显式可选
`mount` 参数（默认/retained 共用 `V1Search`/shared HTTP search core），
HTTP 请求/错误映射与范围见 `docs/api-v1.md` §3 和 `docs/api/openapi-v1.yaml`；
#273/#275 本身不新增响应字段或 context/MCP/CLI 接口（#309 的显式 opt-in
闭集 9 字段响应见下）。#275 仅增加 Web 全文搜索的薄 UI 接入：
从前一固定快照的既有 `GET /api/v1/workspace` 发现可选 mount、只在 Full 全文搜索
显式选择后附加 `mount` 与 exact `snapshot_id`；不新增/修改任何后端 HTTP、查询语言、
索引、预算、context/MCP/CLI 或其它 Web 搜索模式。`validate_mount_search_selector`
为 #273 提供不读候选内容的前置 selector 校验入口。

## Web 全文搜索薄 mount selector（#275）

- **发现与校验**：仅在 Full 搜索视图需要时请求一次
  `GET /api/v1/workspace?snapshot_id=<当前 loaded snapshot 一次编码>`，严格核验响应
  `snapshot_id` 与 `generation` 字面等于当前固定快照，`repositories[]` 每条 mount
  必须是规范非空 workspace-relative 字面路径（非空、无 NUL/控制字符/反斜杠、非绝对、
  无空/`.`/`..` 段、无 `:`、<=4096 UTF-8 字节、无重复）；`selection` 非 null 时仅接受
  合法 `openxref-manifest-mount-subset`/`explicit_mounts` 且 `selected_mounts` 按
  **UTF-8 字节字典序**严格升序（`TextEncoder`+`compareUtf8Bytes`，与 Rust 后端一致，
  不是 JS UTF-16 code unit；因此 BMP `U+E000` 在 supplementary `U+10000` 之前）、
  无重复且精确等于 repositories mounts 顺序；乱序/重复/畸形 payload 被拒绝而不是排序
  或重写掩盖；selector 只展示捕获的 `selected_mounts`，同名 project
  以 `mount — name` 显示、option value 为精确 mount 字面量。普通单仓、legacy/unknown、
  无可用 catalog、畸形/重复/不支持 metadata、workspace 404/409/500/网络失败或错误
  echo 时 selector 隐藏，不提供不可用选项也不宣称可筛选；不阻塞或破坏原有未筛选
  搜索。文件/目录 permalink 初始加载不触发 workspace discovery，直到使用 Full 搜索。
- **请求与默认值**：selector 默认 `All mounts`，保持原未筛选 Full 请求
  (`q/limit=100/offset/snapshot_id`，无 `mount`) 与原显示/URL/历史/结果点击完全不变。
  用户显式选择 mount 后仅在 `mode=full` 搜索（首次提交与 Load more）附加
  `mount=<encodeURIComponent(原文 mount)>` 与 exact `snapshot_id`，一次编码保留空格、
  Unicode、`+`、`%` 与字面 `%2B`（`+`→`%2B`、`%2B`→`%252B`，无二次编码）；不从前端
  project name/文件路径猜 mount，不对未筛选结果做 post-filter。
- **会话/竞态**：搜索会话捕获 exact pin/query/mode/mount，Load more 复用同一组值；
  切换 mount 重置 offset/结果并使旧请求、pending Load more、pending 首屏/workspace
  晚返回失效（请求/epoch 校验）；cross-pin 历史恢复必须精确匹配 loaded pin、catalog 与
  captured selection，缺失 pin、错 pin、无 catalog、mount 不在 catalog/selection 时
  显示 `.search-mount-unavailable`（role=alert）且发出零个 search 请求。
- **四态 scope 与 pending scoped intent**：Full scope 明确区分四种状态——显式
  `All mounts`（`selectedMount=null` 且无 pending/unresolved）、**pending**（scoped
  Full URL 正在异步验证 catalog）、**verified**（`selectedMount` 为已验证合法
  mount）、**unresolved**（验证/请求失败需显式选择）。bootstrap 读取 scoped URL 以及
  `applyUrlState` 接收 scoped URL 的**同步阶段（第一个 await 前）**即建立 pending
  intent（requested literal mount、exact pin、query、URL state、navigation epoch 与
  单调 token），与显式 `All mounts` 严格区分；验证期间 selector 隐藏并显示
  `.search-mount-pending` 占位。pending 期间 Full submit / Enter（原 query 或修改草稿
  后）/ retry / 自动触发 / Load more / 切回 Full 都不发 `/api/v1/search`，URL、pin、
  scope 保持；`ensureWorkspaceMountCatalog` 完成后按 token+epoch 原子转换：成功则
  转 verified 并仅执行一次原 query 的已验证 scoped search，失败则转 unresolved。
  普通未筛选 URL 的晚 workspace discovery 不受影响，仍可正常 All mounts 搜索。
  token/epoch 丢弃晚 catalog 响应：切换 mode 时 pending 不会覆盖新视图（切回 Full
  恢复原 pending scoped URL 并重新等待验证）、Back/Forward 恢复显式未筛选 URL 会清除
  pending、显式 clear 或选择已验证合法 mount 可替换 pending；任何 stale completion
  不得覆盖新意图。**空 Full URL 生命周期**：导航到纯欢迎页（无 file/dir、无 query、
  无 mount 的 Full URL，例如 Back 回空 `/`）会明确失效 pending/unresolved token 并
  清除 scope，旧 scoped 验证晚到也不会复活，欢迎页新搜索是恰一次未筛选 All mounts 请求；
  bootstrap 接收无 query 的 scoped Full URL（合法 mount 或 unknown/empty/missing pin/
  wrong pin）时不会清空 URL 留下孤儿 pending，而是进入同步校验/pending 占位或可交互
  unresolved 提示：合法 mount 验证成功后保留 scoped URL，首次用户查询正常 scoped 搜索；
  非法 mount 显式 clear 后回到普通 `/` 欢迎页且首次查询未筛选。应用内 File→Full 切换
  不经过 URL 导航，仍保留内存中已验证 scope。
- **独立 unresolved scoped intent**：上述恢复失败（以及 scoped 搜索返回
  409 `mount_search_catalog_unavailable`/`unsupported` 或 404 unknown mount）会记录
  独立的 unresolved intent（requested literal mount、requested exact pin、requested
  query、reason、URL state 与单调 navigation/clear token），**不等同于**用户明确选择
  `All mounts` 的 `selectedMount=null`。unresolved 期间任何 Full 搜索 submit / Enter
  （原 query 或编辑后的草稿）/ retry / 自动触发 / mode 切回 Full 都不会发出未筛选
  `/api/v1/search`：提示与 URL 保持不变（若从其它视图切回 Full 则恢复原 scoped URL
  并重新显示提示），零 search 请求。只有显式 `Search all mounts (unscoped)` /
  `Clear mount scope` 或从 selector 选择一个已验证合法 catalog mount 才能清除/替换该
  intent；此时显式未筛选只发一次无 `mount` 请求，显式有效 mount 则恢复 scoped 请求。
  浏览器 Back/Forward 恢复 scoped failure URL 时重新建立 unresolved 提示；显式切到
  非 Full 模式仍按该模式未筛选运行但不清 Full unresolved，切回 Full 仍保持提示。
  stale snapshot `409 snapshot_mismatch` 仍保持原有全局 snapshot changed/Reload 行为；
  busy 503 保持原 inline 错误。
- **URL/history**：scoped Full URL 最小新增 `mount=<literal mount>` 并同时记录
  exact `snapshot_id`（例如 `?q=needle&snapshot_id=<pin>&mount=<mount>`；full 的
  `mode` 仍省略）。未筛选 URL 不加任何参数。刷新/直接链接/浏览器 Back/Forward 走同一
  scope 校验；历史恢复只恢复第一页（Load more 仍只在内存）。无 query 的 scoped Full
  URL（如 `?mode=full&snapshot_id=<pin>&mount=<mount>`）同样保留 URL 并进入同步
  pending 校验，不因 query 为空被重写成 `/` 或留下孤儿 pending；而 Back 到无
  file/dir/query/mount 的纯 Full 欢迎 URL 会清 scope 并使下一次搜索回到 All mounts。
  其它搜索模式 selector
  隐藏，URL/请求永不带 `mount` 或 scope；切入非 Full 不发 `mount`、不显示 scope banner
  且不产生误导；显式切回 Full 时复用内存中的已选 mount 并明确重新显示/发出 scoped
  请求（刷新非 Full URL 则回到 All mounts）。构造的 `mode!=full&mount=...` URL 会忽略
  mount 并以 `.search-mount-mode-note` 说明以未筛选运行。
- **显示与错误**：scoped 结果显示 `.search-scope`（`data-mount` 精确 mount，说明仅搜索
  该 mount 捕获文件且无其它 mount/无 post-filter）；`truncated`/`complete=false` 显示
  `.search-scope-partial`（`truncated` 时另带 `.search-scope-truncated`）分别说明 partial/
  truncated、more available 或 terminal cap；scoped 空结果显示 `.search-scope-empty`：
  完整空页保留 `No matches in mount <mount>`（明确不是 workspace 完整 no-match），
  任何 incomplete/truncated 零命中页显示 partial 且 match existence unknown/not a
  complete search，并明确是否提供已验证续页，绝不宣称 mount 无匹配；显式
  `#search-mount-clear`（`Clear mount scope`）回到 All mounts 未筛选。scoped 404/400 或
  409 `mount_search_catalog_unavailable`/`mount_search_catalog_unsupported` 显示
  `.search-mount-error`（带 `data-http-status`/`data-error-code` 与
  `.search-mount-error-clear`），不隐式回退、不误报全局 snapshot changed；原未筛选
  meta/空结果/错误/permalink/点击打开/单仓行为保持。
- **限制**：仅 Web Full 全文搜索精确 mount selector；不扩展 MCP/CLI/context、其它
  file/symbol/refs 搜索模式、repo filter、全树、远程/部署/权限或 query language；
  不新增后端能力；仅支持具备合法固定快照 mount catalog 的快照；selector 不是 project
  name/regex/子目录；不提供前端 post-filter 或自动 fallback；非 Full 模式下内存保留的
  mount 不进入该模式 URL/请求，刷新该模式页面回到 All mounts；unresolved scoped intent
  需要显式 unscoped/valid-mount 选择才解除，不会因 Enter/重试自动降级；pending scoped
  intent 在 catalog 鉴定完成前同样不发未筛选请求，成功原子转 verified、失败转
  unresolved。独立的 Web `Mount history` 文件栏常驻入口（发现/解释未配置或不可用 UI）
  消费显式 opt-in `/api/v1/file/mount-history`，仅面板验证 capability 与
  captured clean workspace provenance 后发请求（见
  `docs/web-mount-file-history.md`），与 Full 搜索的 mount selector 及普通
  单仓 `File history` 相互独立，不改变本票行为。
- **验证**：hermetic mock 浏览器测试 `web/tests/web-mount-search.spec.ts`（24 项，
  `npm run test:ui`）与真实 Git A/B/多 mount/TCP/Chromium
  `web/tests/web-mount-search-real.e2e.ts`（11 项，`playwright.real.config.ts` /
  CI package job），独立 raw `git show` blob oracle 对拍固定 pin、分页、CRLF Unicode
  点击坐标、global top-K 被其它 mount 占满时 scoped 真实结果、subset/unsupported/
  plain/wrong pin、真实浏览器 Enter 控制与显式 clear 正控、真实 Unicode subset fixture
  （BMP `U+E000` 与 supplementary `U+10000`，CLI 显式 `--mount`，真实 workspace 返回
  UTF-8 排序；两个合法 scoped URL 均恢复且仅搜各自结果；乱序/重复 payload 负控拒绝）、
  真实延迟 workspace 响应的 pending scoped intent（合法/未知 mount 的 Enter/草稿/模式
  切换/Back/Forward、零 unscoped 请求、释放后恰一次 scoped、显式 clear 一次 unscoped、
  普通未筛选 URL 晚 discovery 正常搜索）、空 Full URL 生命周期（正常 UI 选 mount 搜索
  →reload scoped URL 并 gate 真实 workspace→等待 `.search-mount-pending`→浏览器 Back
  回空 `/`：等待中与 release 后均不复活旧 scope 或旧 mount 请求，新查询恰一次
  unscoped；无 query 的合法 scoped URL 保留 URL/pending，验证后首次查询恰一次 scoped；
  unknown/empty/missing pin/wrong pin 无 query URL 进入可交互 unresolved，Enter 零请求，
  显式 clear 回普通欢迎页后首次查询恰一次 unscoped）、乱序发现与首屏/续页、模式切换/
  browser back 和实际 HTTP 请求审计（无隐式 fallback/cookie/跨 pin）；并含 #313
  scope_evidence=1 每页请求记录/同 pin GET 对拍、真实 500/501 per-file cap 尾页区别、
  真实 TCP 旧 8 字段 wire fixture 拒绝及合成负控/续页保留矩阵（见下）。

## Web Full 搜索 scope 证据校验（#313）

仅补齐现有 Web Full 显式 mount 入口对既有 #309 HTTP opt-in 的消费与验证，不修改
HTTP evaluator、不新增 endpoint/capability、不改变其它搜索模式、catalog discovery
或自动换代逻辑：

- **请求**：显式 mount Full 首屏与 Load more 每次都在原 `q/limit/offset/pin/mount`
  GET 后追加字面 `scope_evidence=1`，所有参数仍精确一次编码（空格/Unicode NFC/NFD/
  `+`/字面 `%`/`%2B` 原样保留）；明确选择 All mounts 时不发送 `mount` 或
  `scope_evidence`，旧 8 字段响应与流程（含 Load more）逐字节不变。每次合法显式动作
  仍只有原有的一次 search GET（既有 pinned workspace catalog 生命周期可继续），
  不重复、不新增 probe/fallback、不自动重试/清 mount/换 pin。
- **响应闭集与范围校验**：显式 scoped 响应必须为闭集 9 字段
  `snapshot_id/mount/hits/next_offset/complete/truncated/candidate_files/scanned_files/
  full_scan`；返回 `mount` 必须是规范字面 workspace-relative mount 且字面等于原请求
  mount，`snapshot_id` 必须字面等于原 pin；`hits` 长度 <= 有效 limit 100，每条为闭集
  11 字段 hit（UTF-8 字符串、非负安全整数坐标、nullable 非负 highlight），hit path
  必须在返回 mount 的精确 `/` segment boundary 下，若当前已有 pin 匹配的 catalog 还
  验证最长 segment-boundary ownership（复用现有 pin catalog，不新增数据请求、不做
  浏览器后过滤、不补造 mount、不重复 evaluator）。同时校验 `scanned_files <=
  candidate_files`、非空 hits 要求 `scanned_files > 0`、`complete=true` 要求
  `truncated=false` 且 `next_offset=null`、`truncated=true` 要求 `complete=false`、
  数字 `next_offset` 仅允许非空 hits、`<=10000` 且精确等于 `请求 offset + hits.length`；
  合法的空 hits 且 `next_offset=null`、`complete=false/truncated=true` 尾页（如 501
  per-file cap）仍被接受并如实呈现；非 JSON/HTML 200、旧 8 字段（包括实际正确按
  mount 过滤的 normal/empty/partial）、缺/null/错/非规范 mount、错 pin、额外/缺字段、
  错误 hit shape/计数/offset 全部 fail-closed。不得渲染未验证页或声称 scoped/empty/
  complete/no matches。
- **提交/续页失败与 UI**：首屏失效不提交 results/count/offset/Load more/scoped empty
  或 complete 状态；Load more 失效不追加任何行、不改变已验证页计数/offset/partial
  状态，保留先前已验页且明确提示失败。失败显示 typed `.search-scope-evidence-error`
  （`role=alert`、`data-error-code=search_scope_evidence_unavailable`、
  `data-http-status=502`、`data-requested-mount/pin/query`、`data-failure-kind=
  first-page|continuation`，含 `No unscoped fallback`），保留 pin/mount/q/URL；
  `.search-scope-evidence-retry` 显式重试同 pin/mount/q/offset 的恰一次 scoped GET
  （含 `scope_evidence=1`），`.search-scope-evidence-clear` 只在显式点击后发恰一次
  unscoped GET 并清 URL scope，绝不直接 fallback 到 All mounts。`.search-scope`
  （新增 `data-snapshot`）、`.search-scope-empty`、`.search-scope-partial` 只由实际
  返回且已验证的 scope 证据渲染：完整空页保留原 `No matches in mount <mount>`；
  `complete=false` 或 `truncated=true` 的零命中页改用
  `No matches shown in this partial scoped result ... match existence is unknown and
  this is not a complete search` 并明确是否有已验证续页（无则说明未提供 Load more），
  partial 空结果提示也不再声称存在剩余匹配，绝不宣称 mount 无匹配。保留 #275/#302 的 `viewEpoch`/`searchSeq`/取消/
  selection 与 pending/unresolved mount 的 URL/history/focus 生命周期，晚到 success/
  error 按当前 URL/epoch gate 丢弃，缺 pin 不自动选择当前快照。
- **测试**：`web/tests/web-mount-search.spec.ts`（24 项，hermetic）覆盖全矩阵响应
  负控（非 JSON 200、旧 8 字段 normal/empty/partial、缺/null/错/非规范 mount、错 pin、
  额外/缺字段、hit shape/limit/offset/scan 计数/segment boundary/longest ownership、
  首屏失败不提交 DOM/URL/retry/clear、Load more 失败保留已验证行/meta/offset/partial
  并显式 retry/clear、All mounts 旧参数含 Load more、晚到无效响应 epoch gate、
  complete 空 vs truncated/incomplete 零命中页精确文案对照且断言不出现确定性
  `No matches in mount`）；真实
  `web/tests/web-mount-search-real.e2e.ts`（11 项）覆盖真实 Git A/B 多 mount/Unicode/
  NFC/NFD 字面 mount/空格/+/%/dirty live/subset 固定 pin 上 scoped 首屏+续页与同
  pin/mount GET `scope_evidence=1` 逐行/DOM 对拍、实际 TCP 请求记录每页
  `scope_evidence=1`/无 fallback/All mounts 旧参数、500/501 per-file cap 尾页空结果
  `complete=true,truncated=false` vs
  `complete=false,truncated=true,next_offset=null` 且无 continuation 的区别、以及
  真实 TCP 正确过滤但旧 8 字段 wire fixture 的 normal/empty 拒绝（不读取/恢复旧敏感
  历史）。HTTP 契约、库层 evaluator、context/MCP/CLI 与其它 Web 搜索模式不变。

## API

`xref_index::search::Searcher`（同时经 `xref_index` 根导出）：

- `search_in_mount(mount, &Query, limit) -> Result<SearchOutcome, MountOwnedSearchError>`
- `search_in_mount_with_deadline(mount, &Query, limit, Option<Instant>)`
- `search_in_mount_with_checkpoint(mount, &Query, limit, check_deadline)`
- `search_in_mount_with_checkpoint_and_budget(mount, &Query, limit, check_deadline, budget)`
- `search_in_mount_with_phase_metrics(mount, &Query, limit) -> Result<(SearchOutcome, SearchPhaseMetrics), MountOwnedSearchError>`

没有 mount selector 的既有 `Searcher::search*` 方法签名、结果、排序、计数、预算与
deadline 行为保持不变；选择器路径只是给同一 evaluator 增加一个已校验的作用域。

`MountOwnedSearchError` 为失败关闭的 typed error：

- `EmptyMountSelector`：空 selector；
- `InvalidMountSelector { mount, reason }`：非规范 workspace-relative 路径（绝对
  路径、反斜杠、空段/`.`/`..`、控制字符、`:`、超长等）；
- `WorkspaceMountCatalogUnavailable { reason }`：快照 manifest 没有
  `workspace_repositories` mount catalog（普通单仓/legacy/unknown）；
- `UnsupportedWorkspaceMountCatalog { reason }`：catalog/selection 元数据畸形、
  不支持、重复、计数不一致或 provenance 不安全，无法安全判断归属；
- `UnknownMount { mount }`：规范化 selector 不在该快照 catalog 中（project name、
  非 mount 子目录、未 trim/大小写不同的字符串均不匹配）；
- `MountNotInCapturedSelection { mount }`：显式 capture selection 快照中，selector
  不在捕获的 `selected_mounts` 内；
- `Query(QueryError)`、`DeadlineExceeded(SearchDeadlineExceeded)`、
  `ReadBudget(SearchReadBudgetError)`：保留既有 query/deadline/共享 read-budget
  的 typed 语义；其它内部错误为 `Search { message }`。

## Selector 与 catalog 规则

- selector 是已加载快照的 `workspace_repositories.repositories[].mount` 中一个
  **规范化相对 mount 的精确字面身份**；不是 project name、regex、glob 或请求外部
  目录。合法含空格、Unicode、`+`、`%` 的 mount 按原字节精确保留（`/` 仅作路径段
  分隔），不 trim、不 normalize、不做大小写重写（例如 `./a//`、`a/`、`A` 不会
  变成 `a`）。
- 只接受带合法 `workspace_repositories`（`schema_version=1`、
  `kind=openxref-workspace-repositories`、`mode=repo_manifest_mounts`）的固定快照；
  catalog 在快照加载时由 immutable manifest 元数据校验/构建，错误只保存为 typed
  状态，不影响默认加载和默认搜索。校验复用既有 workspace provenance 规则：entries
  字段闭集、mount 路径规范、无重复、每 mount 捕获文件数与按捕获所有权计算的值一致、
  `source_revision` 合法、可选 `selection` 区块与 repositories/文件总数一致。
- 与单授权 mount 文件历史的“拒绝嵌套/重叠”校验不同，本 API 的 catalog 允许
  父/子嵌套 mount（例如 `a` 与 `a/tools`），并按捕获时的 **longest segment-boundary
  ownership** 归属：`path == mount` 或 `path` 以 `mount + "/"` 开头，最长 mount
  胜出。嵌套 mount 不归父，同前缀 sibling（`a` 与 `a2`、`a/tools` 与 `a/tools2`）
  不互归，同名 project 不混淆，非 Git mount 照常可查；未归属任何 catalog mount 的
  root 文件不可被任何 mount 选中。判断完全基于捕获文件路径与 manifest mount
  catalog，不使用 `files.repo` project name，也不使用裸 `starts_with`。
- 校验/搜索只读取已加载 snapshot 的内存元数据、mmap 内容包和 SQLite 快照元数据，
  不访问 live source root、不执行 Git、不发网络请求、不读 CURRENT。显式 pin 的
  旧 generation 始终按自身捕获内容回答。

## 候选限制与诚实计数

- 在内容读取、regex/literal 匹配、`PER_FILE_MATCH_CAP`、全局 top-K 截断之前，
  trigram 候选集合先按 mount ownership 过滤；无 trigram constraint 的 full scan
  只迭代该 mount 拥有的固定顺序文件，不先跑全局 top-K 再过滤。
- 现有 literal/regex/case/lang/path 语义、固定 `(path,id)` 排序、hit 字段/排序、
  `truncated`、`full_scan` 解释保持一致：`candidate_files`/`scanned_files`/
  `files_matched`/`content_read_files`/`content_read_bytes` 以及 `truncated` 只反映
  所选 mount 内的候选/扫描/命中；无 trigram constraint 的 mount 内全扫仍报告
  `full_scan=true`（候选/扫描数为该 mount 内文件数）。相位诊断计数中的
  `non_ascii_files` 仍为快照级既有字段；`candidate_order_rank_lookups` /
  `candidate_order_sorted_files` 对应过滤后的 scope 候选数。
- deadline 检查与共享 `SearchReadBudget` 的内容读取 hook 只作用于 owned 候选；
  拒绝时返回 typed deadline/budget 错误且不读取非所属内容。

## 测试与固定 fixture

`crates/xref-index/tests/mount_owned_search.rs` 使用真实临时 Git/`.repo` fixture：

- 同名 `shared/project` 在六个 mount 重复：父 `a`、嵌套 `a/tools`、同前缀 sibling
  `a2`、`b`、非 Git 邻接 `vendor dir+50% 空格`、含空格/Unicode/`+`/`%` 的 target
  `z target+100% 中文 空格`；另有未归属 root 文件。
- 固定身份/时间/branch/内容，断言固定 commit SHA；A/B 两次固定 generation 各 pin
  不同 HEAD/内容，并用 `git show <fixed-commit>:<path>` raw Git blob + 逐文件 matcher
  oracle 对比精确 hit 顺序/字段/计数。
- 覆盖 selector 为空/非规范/未知/project name/未 trim/大小写、捕获 selection 外
  mount、缺失/legacy/畸形/计数不一致 catalog 的 typed 失败关闭；全局 top-K 全落在
  其他 mount 的负控下指定 mount 仍返回真实 K；嵌套/前缀/同名 project/非 Git/Unicode
  mount 隔离；无 hit、regex、case、path/lang 组合；deadline/共享 read-budget 拒绝且
  预算 spy 只见 owned 文件长度；rename 掉 live workspace 后仍仅从快照得到相同结果。

运行：

```powershell
cargo test --locked -p xref-index --test mount_owned_search
cargo test --locked -p xref-index
cargo clippy --locked -p xref-index
cargo fmt --all -- --check
```

本地实跑（Windows 原生 + WSL Ubuntu/Linux，Git 2.43）：新增 6 项测试均通过，固定
commit SHA 在两平台一致；Linux/macOS 常规 CI 执行 workspace 测试。

## 限制

- 仅支持已有明确 `workspace_repositories` mount catalog 的固定快照；普通单仓、
  legacy/unknown/畸形/不支持元数据返回 typed error，不悄悄退化为全仓或 CURRENT。
- selector 只接受精确、规范化、已捕获的 mount identity；不解析 project name、不选
  mount 内子目录/文件、不支持未捕获 mount。
- 不新增 repo manifest 方言、自动 topology 发现、linked-worktree 新布局、全树索引、
  跨项目搜索、query-language `repo:`、生产配置或授权语义；除 #273 的显式 `mount`
  HTTP 选择器、#275 的 Web Full 全文搜索薄 selector 与 #309 的显式
  `scope_evidence=1` opt-in 闭集 `search-scope-response.schema.json`
  （含 evaluator-resolved canonical `mount`；#310 仅在既有 MCP
  `openxref_search` 显式 `mount` 时薄适配该 HTTP opt-in 并校验证据，不新增
  工具/endpoint），以及 #311 仅给既有 context `kind=search` 增加 optional
  `mount` 并复用同 evaluator/9 字段证据（#312 仅在既有 MCP `openxref_context`
  search item 薄适配该 HTTP 分支并按请求 index/kind/pin/mount 绑定响应证据，
  不新增工具/kind/endpoint/counter）外，不新增 CLI/context 其它接口或额外
  响应字段；不宣称性能优化或客户端已修复。

## HTTP opt-in scope evidence（#309）

- **opt-in**：`GET /api/v1/search` 仅当 raw query 含 decoded key
  `scope_evidence` 且一次严格 form/percent/UTF-8 decode 后值为精确 `1` 时进入
  新分支；必须同时提供显式非空 `snapshot_id` 与 `mount`。opt-in 分支严格
  闭集 query whitelist 与一次 decode；空/其他值、null-like、畸形编码、重复
  decoded key（含 `%73cope_evidence` 变体）与未知额外参数为 400，外层 raw query
  字面值/结构 400 先于 pin（错 pin + `scope_evidence=true` 为 400，而错 pin +
  合法 `scope_evidence=1` + `offset>10000`/unknown mount 为 409）；缺/空 pin
  400；非空错/padded/CURRENT pin 409；opt-in 下缺/空 mount 400（未 opt-in 不
  执行该检查，空/非法 mount 到 selector 阶段才拒）→ `limit` clamp `1..=200`
  （不报错）→ `offset>10000` hard bound 400（先于 selector/catalog/selection，
  opt-in 与未 opt-in 一致）→ selector/catalog/selection 错误沿 #273 固定安全
  映射（非法 400、unknown/unselected 404、legacy unavailable/unsupported 409）
  → query/deadline。旧未 opt-in 请求（unscoped/#273/#275 Web/context/MCP/CLI）
  保持原 8 字段响应与 query 行为逐字段/字节不变。
- **响应**：opt-in 成功 200 使用新闭集 9 字段
  `docs/api/schemas/search-scope-response.schema.json`；原 8 字段保持同 pin/
  同 mount 非 opt-in 响应逐字段相等，仅新增 `mount` = #272 evaluator-resolved
  `MountSearchScope` 返回的 validated catalog canonical mount literal（不是
  HTTP 外层 echo 请求值）。空命中、`complete=false`/`truncated`/`next_offset`
  后续页、full scan、regex 与无 finite candidate 等所有成功 200 都带 `mount`；
  400/404/409/504 失败响应绝不伪造证据；不做 post-filter/第二遍扫描/额外
  source read/本地预算重算。默认与 retained 固定代 router 共用同一 core，
  保留 queue/lease/HEAD GET fallback/h2c cancel/deadline 504；不新增
  endpoint/capability/feature/limit/索引格式，不改 MCP/Web/CLI/context
  （#310 在既有 MCP `openxref_search` 上薄适配本 HTTP opt-in，仍不新增
  endpoint/capability/feature/limit 或改变本 HTTP 契约）。
- **库层与测试**：新增 `Searcher::search_in_mount_with_checkpoint_and_budget_and_scope`
  返回 `(SearchOutcome, String)`，字符串取自 selector 二分验证后的 catalog
  slot；outcome 与既有方法一致且无额外读取/扫描。旧 `search-response.schema.json`
  仍只接受 8 字段并验证旧响应；新 scoped validator 必须拒绝实际旧响应（普通
  命中/空命中/缺字段/错 mount），schema 通过本身不宣称 scope 生效。真实
  Git A/B `.repo` 多 mount（同名/父嵌套/邻居/Unicode/+/% /subset）、默认与
  retained 真实 TCP、raw Git blob/UTF-16 oracle、scope K vs global K、多页/
  offset/无命中/literal+regex/full scan、dirty 隔离、错误矩阵与 compound-invalid
  优先级、504 无证据、旧 8 字段逐字段对拍、旧响应 fixture 与安全脱敏历史直接
  父提交重建的旧 binary（忽略未知 `scope_evidence=1` 仍按 #273 selector 筛选并
  返回旧 8 字段，不能通过新 scoped schema）负控见
  `crates/xref-index/tests/mount_owned_search.rs`、
  `crates/xref-server/tests/search_mount_selector.rs` 与
  `tools/test_api_v1_schema.py`。Web 侧消费与验证见上方 #313 小节。

## Context search item 显式 mount（#311 HTTP；#312 MCP 薄适配）

- **请求边界**：仅既有 HTTP `POST /api/v1/context` 的 `kind=search` 增加可选
  omitted-only 字面 JSON 字符串 `mount`；不新增 kind（仍八种）、work counter/
  endpoint/capability/独立算法，不改 Web/CLI，HTTP evaluator/预算不变（#312
  仅在既有 MCP `openxref_context` search item 本地闭集 schema 增 optional
  `mount`、双 parser 等价校验、单次同 pin POST 原值转发与响应 index/kind/pin/
  mount 绑定，不新增工具/kind/endpoint/counter/续页）。`mount` 缺省保持 #263 旧
  8 字段 item/response/错误/预算逐字段不变且不新增默认 scope 字段；显式 JSON
  null/number/bool/array/object 或 item 级 `snapshot_id`/`root`/`offset`/
  `cursor`/`pin`/未知字段是外层请求结构 400 且零 item work。present 字符串含
  空/非规范/空格/Unicode NFC/NFD/`+`/`%` 保留原字节，不 trim/解码/归一化。
- **执行与响应**：沿用 batch top-level exact pin（错 pin 批级 409 先于 mount/
  business；结构 400 仍最优先），item-local 实际顺序为既有 batch deadline
  入口检查（已过期先报 `batch_deadline_exceeded` 零读取）→ 严格 `limit` 0/>200 →
  显式 mount #272/#309 selector/catalog/selection 错误（400/404/409，候选读取
  之前）→ q business → 源读取期间共享预算/期限。显式 mount 直接走 #272
  `search_in_mount_with_checkpoint_and_budget_and_scope`（与 #309 同一 evaluator
  与 canonical scope，不全局搜索后过滤、不做第二遍/额外 GET/跨 item 缓存），
  成功 data 使用闭集 9 字段 `search-scope-response.schema.json`，`mount` 来自
  evaluator-resolved canonical catalog slot 而非请求 echo；与同 pin/mount/q/
  limit、固定 `offset=0` 的 GET `scope_evidence=1` 响应逐字段等价（无共享预算
  触发时），空命中/partial/`next_offset` 同语义；续页仍用显式 GET
  `scope_evidence=1`+pin/mount/offset。`context-response.schema.json` 的
  kind=search data 为严格互斥旧 8 字段 `search-response` 或新 9 字段
  `search-scope-response` `oneOf`；`context-item-error.schema.json` 增加
  `mount_search_catalog_unavailable`/`mount_search_catalog_unsupported`。
- **共享预算**：候选扫描与 coordinate render 两处实际 source 读取都经同一
  `ContextWorkBudget` 前后 hook（读前 deadline + 长度准入，读后按实际字节计
  入 `work.file_bytes_read`）；no-hit/Unicode superset/短 literal full-scan/
  regex 也按实际 source 计费，不把 graph/metadata/response bytes 当源码，只读
  取/计费所选 mount 候选/命中、不读其它 mount 源码。精确 8 MiB 边界上零-source
  合法 sibling 仍成功，后继正读取 typed `batch_limit_exceeded` 无 data、尾项
  skipped；2 MiB response/16 items/5 s deadline 与 `work.search_items_ok`
  兼容不变。#312 MCP 只透传该 HTTP response/work/budget，不本地重算预算；
  无 mount 成功必须保持旧严格 8 字段、显式 mount 成功必须为严格 9 字段且
  `mount`/`snapshot_id` 与请求 item/pin **双向**绑定（request/response 任一
  侧为 search 即要求两侧同 index/kind search，未经请求的 scoped result 不得
  作为成功呈现；通用原则：scope 证据必须由请求绑定，既禁止回显未应用请求值/
  由 hits 推导 scope，也禁止接受未请求 mount 证据）；search item-local 错误
  按闭合 `context-item-error.schema.json` 校验（缺/空/错类型/未知 code/非法
  limit 或 batch_limit/deadline 条件不符均 fail-closed internal，校验后不落入
  success data 分支），合法错误/siblings 原样保留；畸形/错位/错 mount/错 pin
  的 200 success fail-closed typed internal，旧 server 批级 400 原样保留。
  默认与 retained 固定代 context router 共用同一 parser/
  `v1_context_in_with_deadline` 预算/evaluator/lease 与错误/退化约定。真实 Git/
  `.repo` A/B 多 mount/父子嵌套/近邻/Unicode/`+`/`%`/dirty/raw blob UTF-16
  oracle、global top-K 负控、direct GET scope_evidence 对拍、subset/unsupported/
  legacy 错误与 retained parity 见 `crates/xref-server/tests/search_mount_selector.rs`；
  真实 2×2 MiB 精确 8 MiB 边界与 request 结构矩阵见
  `crates/xref-server/tests/context_search.rs`；真实 TCP schema 与语义见
  `tools/test_api_v1_schema.py`。HTTP 契约不涉及 context 续页、全树或
  Android17 测量；#312 仅在既有 MCP `openxref_context` search item 薄适配本
  HTTP 分支与响应 evidence 绑定，不自动续页（续页仍走既有单独
  `openxref_search`/GET），不新增工具/kind/endpoint/counter。
