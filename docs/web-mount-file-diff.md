# Web 固定多仓 pair 单授权 mount 文件 diff 面板（#295）

本切片只增加 Web 只读面板：在 #294 CLI 显式固定双快照 pair 与 #292
`GET /api/v1/file/mount-diff` 之上，为当前选中文件展示同一授权 mount 的
固定 old→new diff 证据；不新增后端 evaluator、CLI/MCP/context、权限范围、
跨 mount/全仓 diff、自动切代、hot-switch 或源码/line-link 跳转。

## 能力与入口

- 独立能力三重校验：`features.mount_file_diff === true` **且** `endpoints`
  包含 `/api/v1/file/mount-diff` **且** 闭集 `mount_file_diff_pair` 恰好包含
  非空字符串 `old_snapshot_id`/`new_snapshot_id`；`new_snapshot_id` 必须逐字节
  等于 `capabilities.snapshot_id`（不 trim/padded），且打开时等于当前已验证
  文件视图的 loaded snapshot/current file pin。A=A 合法。
- 绝不借用单仓 `file_diff`/`file_diff_pair`、mount-history/blame 能力或映射。
  默认/未知/缺失/畸形/不匹配/new padded pair 不显示 `.mount-diff-open` 入口，
  不请求 `/api/v1/workspace` 或 `/api/v1/file/mount-diff`。
- 只有当前文件路径是合法 workspace-relative 路径且上述能力/pair/snapshot
  一致时才在 filebar 显示 `Mount diff` 入口；单仓 `File diff` 入口保持原策略，
  两者按钮和面板独立互斥。

## 请求与严格响应校验

- 面板先验证固定快照 workspace catalog 与当前路径的最长 segment-boundary
  mount 归属、clean captured Git provenance/recorded commit、mount/project/path
  身份；任何缺失/冲突在发业务请求前 typed provenance 失败并保持文件可读。
- 唯一业务请求：`GET /api/v1/file/mount-diff?old_snapshot_id=<pair old>&new_snapshot_id=<pair new>&path=<literal workspace path>`；
  每个值只 `encodeURIComponent` 一次，不发送 extra/unknown/budget/cursor/root/commit
  参数，使用 #292 固定默认预算（context_lines=3、max_output_bytes=262144、
  max_lines=2000、timeout_ms=5000），不重试、不补参数、不回落单仓 diff。
- 响应按 #292 闭集 26 字段和语义 helper 严格验证后才渲染：snapshot pair、mount、
  project_name、recorded commits、workspace_path/repo_relative_path/path 与请求和
  已验证 catalog 一致；olds/new commits/blobs/OIDs、same_blob、精确默认预算、
  fixed diff_note、hunks/line 闭集与 header 数字/坐标/EOF marker/顺序/gap、
  partial 原因顺序与 complete/truncated/shallow/output_bytes/line_count 耦合、
  clean/same-blob/zero-bytes 规则均 fail-closed；任何多余/缺失/伪造字段或不可能
  组合渲染 `.mount-diff-provenance-unavailable`，不当作成功或空 diff。
- 成功面板用 text 节点渲染原始文本（绝不当 HTML），展示 old→new 方向及
  recorded/diff commits、mount/project/workspace/repo-relative path、same_blob、
  partial 原因/预算与真实行号；缺失/mode-only/不可读等 409 只显示 typed error，
  不伪装成空完整 diff。

## 错误与生命周期

- 503 `busy` 渲染 `.mount-diff-typed-error.mount-diff-busy` 并保留文件正文与 URL；
  409 `snapshot_mismatch` 增加 `.mount-diff-snapshot-mismatch`；authorization/
  provenance/uncaptured/mode-only/missing-object/HTML fallback/非 JSON 2xx 均
  明确区分且不回退单仓 diff/history/blame。所有错误消息不暴露主机路径或授权配置。
- 面板状态由独立 token + panel 引用 + viewEpoch/detailEpoch/current path/
  snapshot/current file pin/pair 当前值/连接状态多重守卫；切文件、目录导航、
  Back/Forward、reload、关闭重开、重复点击或能力重发现时，迟到响应直接丢弃；
  关闭清空右栏但不改动文件正文、URL/history 或其他入口。

## 测试

- `web/tests/web-mount-diff.spec.ts`（hermetic）：能力三重门禁与 file_diff_pair
  不借用、零请求、正例身份/hunk/行号/XSS text 渲染、A=A same blob、partial cap、
  shallow same blob、Unicode/空格/`+`/字面 `%2B`、busy/typed 409/HTML/非 JSON、
  18 类伪造响应负控、迟到响应/重复点击/面板互斥。
- `web/tests/web-mount-diff-real.e2e.ts`（真实 #294 `xref serve` + loopback TCP +
  Chromium）：两同名相邻 Git mounts A/B/C dirty live，真实 HTTP/raw Git diff
  oracle 对拍普通/特殊路径/CRLF/no-final-LF/same blob/partial/mode-only/
  missing-object/409；A=A；错误授权根；无旗标默认零调用零入口；受控 mock 仅用于
  busy 与伪造成功响应并明确 assert fail-closed。已加入 `playwright.real.config.ts`。
