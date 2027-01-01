# Web 固定多仓快照单文件 mount 历史面板（#279）

本文件说明 Web 对既有显式 opt-in `GET /api/v1/file/mount-history`
（#261/#262/#266/#268/#271）的最小只读消费。它是 `docs/api-v1.md` §4.8 与
`docs/git-history.md` 的 UI 补充，不新增历史 API、不改变后端 Git/查询/索引
行为，也不改变普通单仓 `File history`（`GET /api/v1/file/history` /
`/api/v1/file/history/pages`）或 #255 跳转行为。

## Capability discovery（仅显式路由注册时）

- 默认 router、retained HTTP、无 `--mount-history-root` 的 CLI `serve()`、
  Web/MCP 不宣称 mount history：默认 `/api/v1/capabilities` 保持 36 endpoint /
  34 feature / 76 limit，无 `mount_file_history` 字段或端点。
- 只有显式注册 `GET /api/v1/file/mount-history`（嵌入方 opt-in 构造或 CLI
  `--mount-history-root MOUNT=ABSOLUTE_LOCAL_ROOT` 非空映射）时，capabilities
  才新增：
  - `features.mount_file_history: true`
  - `endpoints[]` 末尾的 `/api/v1/file/mount-history`（37 endpoints / 35
    features；76 limits 不变）
- `docs/api/schemas/capabilities-response.schema.json` 与
  `tools/test_api_v1_schema.py` 强制 feature/endpoint 成对；绝不在 capabilities
  暴露本地绝对 root、authorization mapping、repo/project name 列表或 Git
  object storage。普通 `file_history` / `file_history_pages` 字段与
  `mount_file_history` 明确独立。

## Web 行为与入口

- 文件视图 `#filebar` 常驻显示独立 `Mount history` 按钮
  （`.mount-history-open`），它是发现/解释“未配置或不可用”状态的入口，不按
  capability 或 catalog 验证结果隐藏；点击后打开的右侧面板为
  `.mount-history-panel`（标题 `Mount file history`），普通 `File history`
  按钮（`.file-history-open`）保持单仓路由/分页/blame/diff/#255 行为不变。
- 面板首先读取当前固定 snapshot 的既有 `GET /api/v1/workspace?snapshot_id=<pin>`
  并严格校验 mounted workspace catalog（固定 pin、canonical mount 列表、
  selection 若存在必须一致）。只有以下条件全部满足才请求
  `GET /api/v1/file/mount-history`：
  1. capabilities 同时宣称 `features.mount_file_history === true` 与
     `endpoints` 包含 `/api/v1/file/mount-history`；
  2. workspace catalog 为已核实的 mounted catalog；
  3. 请求的 literal workspace path 按最长 segment-boundary mount 归属唯一
     命中一个已验证 catalog mount；
  4. 该 mount 在 catalog 中有非空 project 名，且完整通过 #190/#192 clean
     Git captured provenance 校验：扁平 `revision_status=clean`、完整小写
     40/64 位 `revision`、`observed_head=revision`、`dirty=false`、
     `reason` 与嵌套 `source_revision.reason` 一致、`files` 等于
     `source_revision.capture.captured_files`；嵌套 `source_revision` 复用
     #255 的 `verifiedCleanGitSourceRevision` 闭集校验（`schema_version=1`、
     `kind=git`、`status=clean`、非空 reason、`commit=observed_head`、
     `dirty=false`、完整 16 字段 capture、无 modified/untracked/worktree dirty、
     捕获前后 HEAD 稳定且指纹合法）。缺失/冲突/不可信 provenance（例如扁平
     clean 但 `dirty=true`、`source_revision` 缺失或 dirty/unknown、commit
     与 observed_head 不一致、capture 缺失/计数或身份冲突、dirty/unknown
     catalog）时 fail closed 为 provenance 未确认，零 mount-history 请求；
     该校验只用于 mount-history 专用入口，不改变 Full 搜索 mount selector
     的普通 catalog 能力。
- 请求只发送 `GET /api/v1/file/mount-history?snapshot_id=<literal
  snapshot_id>&path=<literal workspace-relative path>`，无 body，不发送
  `root`/`mount`/`project`/`commit`/`revision`/`repo` 或额外 bounded 参数
  （由服务端使用既有默认 bounded 值）；路径只编码一次，不对空格/`+`/literal
  `%`/NFC/NFD 做 trim/归一化或猜测。

## 响应验证与显示

- 严格校验闭集 18 字段响应：`snapshot_id` 必须等于固定 pin；`mount` 必须等于
  最长归属 mount；`project_name` 等于该 mount 的已验证 project；`recorded_commit`
  必须等于 catalog 中该 mount 的 clean commit（同 project 名或同 OID 的其它
  mount 不能混淆）；`workspace_path` 等于请求字面路径；`repo_relative_path`
  等于该 mount 下的精确后缀；entries 为闭集七字段 commit 元数据，commit
  必须唯一且为完整小写 40/64 位 OID。响应还复用 #220/#262
  `check_file_history_data_semantics` 的本地可验证语义口径：必须回显固定请求
  默认值 `limit=20`/`max_commits_scanned=256`/`max_output_bytes=262144`；
  `commits_scanned` 在 1..max 内；`output_bytes` 必须精确等于各 entry 按 Rust
  serde_json 紧凑字段顺序（commit, parents, author_name, author_email,
  author_time, committer_time, subject）序列化后的 UTF-8 字节总和（空 entries
  必须为 0，非空 entries 不可能为 0），并保留原始 JSON 十进制 token 以精确
  处理差 JS 精度范围的 signed i64 时间戳；`author_time`/`committer_time` 必须
  为合法 signed i64 整数（拒绝小数、指数/非规范整数和越界值）。`renames_followed=false`
  且 `rename_boundary_note` 必须等于固定生产文案；`incomplete_reasons` 必须
  唯一、按生产顺序，`complete`/`truncated`/`shallow` 与 reasons 精确耦合；
  `limit_reached` 要求 `commits_scanned >= limit+1` 且无 output cap 时
  entries 数量等于 limit；`commit_scan_limit_reached` 要求
  `commits_scanned == max_commits_scanned`；`output_byte_limit_reached` 要求
  entries 数量严格小于 min(limit, commits_scanned)。任一不匹配、语义不可能或
  malformed success 都拒绝为 provenance 未确认，不当作成功、不 fallback。
- 成功面板显示：workspace path、server 返回的 mount、repo-relative path、
  project、recorded commit、近期 commits（commit/parents/author/time/subject）、
  range/limit/scan/output 说明、rename boundary note、partial/shallow/truncated
  及 `incomplete_reasons`。`complete=false` 且 entries 为空时显示
  `.mount-history-empty-partial`（明确“不是完整空历史”），仅 `complete=true`
  且零条时为 `.mount-history-empty`。时间显示通过统一 `formatHistoryTime`
  处理：JS Date 有效范围内的正常/零/负时间显示 ISO；超出 Date 范围或合法
  signed i64 极值（包括 `8640000000001`、i64 min/max）不抛 RangeError、不
  变成来源未知，而是显示明确标注的原始 Unix seconds（mount history 保留原始
  JSON 十进制 token；普通单仓/目录历史在 JS Number 超出安全整数范围时明确
  标注精度限制）。不提供多仓分页/Load more、任意 revision
  跳转/版本验证控件、自动加载、跨挂载 diff/blame 或全树预索引。
- 交互状态严格区分：
  - 授权/能力未配置：`.mount-history-not-configured`
    （`data-error-code=mount_file_history_not_configured`，
    `data-error-kind=authorization_not_configured`）；capability 缺失或
    endpoint/feature 不成对时零 mount-history 请求、零单仓 history 请求。
  - 无法确认来源：`.mount-history-provenance-unavailable`
    （`data-error-code=mount_history_provenance_unconfirmed`，
    `data-error-kind=provenance_unconfirmed`，`data-detail-code` 区分
    workspace catalog 未核实、未挂载、无 owner、dirty/unknown commit、
    pin/path/mount/project/commit 不匹配、malformed success 等）；不发送或拒绝
    结果，且不 fallback。
  - 404/HTML SPA fallback：`.mount-history-html-fallback`
    （`data-error-kind=html_fallback`，`data-http-status` 记录实际 404 或 200
    HTML）；只对 JSON typed envelope 当 typed error。
  - typed server error：`.mount-history-typed-error`（保留 server
    `data-error-code` 与 `data-http-status`，`snapshot_mismatch` 另带
    `.mount-history-snapshot-mismatch`）；区分授权未配置/404/HTML fallback/
    请求失败等。
- 所有错误/迟到响应都保持文件可读、编辑器与文件栏可用，不改变 URL/history；
  关闭面板 (`Close`)、文件切换、目录导航、Back/Forward、pin/generation 变化
  通过 `fileHistoryToken` + `viewEpoch`/`detailEpoch`/path/snapshot/panel
  connected 检查丢弃迟到 workspace/mount-history 响应，绝不复活旧面板或发旧
  目标的第二次请求；任何 mount-history 路径都不会调用 `/api/v1/file/history`
  作为回退。

## 限制

- 仅消费既有显式 opt-in loopback/嵌入方授权范围；不自动开启 mount history，
  不扩权限，不改 CLI loopback/授权边界，不改 MCP/retained/CLI/context。
- 仅固定快照单授权 mount 单文件近期历史：无多仓分页、任意 revision 跳转、
  自动加载、跨挂载 diff/blame/聚合历史/全树预索引；不按裸 commit 猜版本。
- 后端拒绝嵌套/重叠 mount；Web 请求前以最长 segment-boundary ownership 校验
  catalog，但该 catalog 仍交由后端对 overlap/授权/provenance fail closed。
- 未验证/不声明 Windows/macOS 官方 Repo split layout、AOSP 全树、Soong、
  部署、Repo `--worktree` 或 Repo+shallow/promisor/缺对象组合；真实 e2e 使用
  公开临时合成 Git fixtures。

## 测试

- hermetic mock：`web/tests/web-mount-history.spec.ts`（13 项，`npm run test:ui`）
  覆盖最长 mount/同项目名/邻近 `a2`/NFC/NFD、精确 pin/path 请求、无
  root/mount/project/commit/revision/额外参数与无单仓 fallback、pin/path/
  mount/project/commit malformed success、partial/shallow/truncated/empty
  partial/complete empty、未配置/来源未确认/dirty catalog/非挂载路径、404/200
  HTML fallback、typed 4xx/5xx、迟到响应/文件切换/关闭/Back/stale workspace
  discovery、普通单仓 File history 回归；另覆盖真实形态 clean workspace
  正控与 flat dirty/status/revision/observed_head/reason 冲突、source
  dirty/unknown/缺失、capture 缺失/dirty/计数冲突/truncated/extra-key 全部零
  mount-history 请求；重复 commit 重算 bytes、limit/scan/output 耦合、空/
  非空 output_bytes、固定请求默认值改写、小数/指数/越界 i64、rename note、
  reason 顺序等语义不可能响应拒绝；合法负数/越界/i64 min/max 原始秒显示与
  普通单仓时间格式回归。
- 真实 Git/TCP/Chromium：`web/tests/web-mount-history-real.e2e.ts`（6 项，
  `playwright.real.config.ts` / CI package job）用临时多 Git mounts（同名
  不同 commit、同 OID 副本 mount、`a`/`a2` 邻近、NFC/NFD、空格/`+`/`%`、
  parent/child commits、21+ commits limit partial、真实 `.git/shallow`、
  超长 commit subject 触发 output-cap 空 partial、`git hash-object -t commit
  -w --stdin` 构造 author_time=8640000000001/committer_time=1700000000 的
  clean raw commit）、真实后端 clean captured workspace provenance 正控、
  独立 raw `git log` oracle、真实 opt-in `xref serve --mount-history-root`
  loopback TCP + Chromium，并覆盖默认无 capability/真实静态 HTML fallback、
  未授权/错 root、嵌套 overlap、旧 pin/dirty、延迟真实响应跨文件/关闭/
  Back/Forward、合法越界时间戳真实 HTTP 200 与原始 Unix seconds 显示、
  非法 pin/path/mount/commit/malformed response 及请求序列审计（无 root/
  非目标 history 请求、无单仓 fallback）。默认/普通单仓真实回归继续由既有
  `file-history-real.e2e.ts`、`file-history-pages-real.e2e.ts`、
  `file-history-version-real.e2e.ts` 与 `web-mount-search-real.e2e.ts` 覆盖。

## MCP sibling（#301，`openxref_mount_file_history`）

`xref mcp` 新增第 27 个只读本地工具 `openxref_mount_file_history`，薄映射本文
消费的 `GET /api/v1/file/mount-history`；不改变 Web/HTTP/CLI/库/索引/授权或旧
26 工具，不做分页/热切/fallback。严格闭集 schema required raw 非空
`snapshot_id` + literal normalized workspace `path`，optional strict integers
`limit` 1..=100 default 20 / `max_commits_scanned` 1..=4096 default 256 /
`max_output_bytes` 1..=1048576 default 262144（沿用 #262 现有范围/默认，不新增
预算参数，绝不 clamp）；本地结构/边界非法 typed 400 零请求，合法恰一 GET
编码一次。200 响应保留 #262 闭集 18 字段与 7 字段 entries（无 wrapper，text
JSON 相等），Rust validator 校验字段名双向闭集、唯一 entry commit、精确
serde_json compact `output_bytes`、rename note 与 reason/flag/预算耦合；Rust 与
Python `check_mount_history_data_semantics` 共用
`tools/fixtures/mount-file-history-validator-parity.json`（10 正控/66 负控）。
真实临时多仓 Git/CLI serve/TCP/stdio/raw Git history oracle 与受控 mock 在
`crates/xref-cli/tests/mcp_mount_file_history_serve.rs`；官方 SDK 1.27.0 与
历史 report verifier 26-tool 档位同步更新。
