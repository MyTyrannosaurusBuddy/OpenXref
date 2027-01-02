# 固定多仓快照 pair 同授权 mount 单文件 diff HTTP 适配（#292）

这是 #290 库接口 `pinned_mount_file_diff_for_snapshots` 的显式 opt-in HTTP
薄适配：`GET /api/v1/file/mount-diff`。仅新增 HTTP opt-in 路由、服务侧构造器
与契约测试/文档；不新增 CLI/Web/MCP 入口，不做自动选代/retained 热切、跨
mount/全仓 diff、公开部署或授权扩大，不改变默认/retained/单仓
`GET /api/v1/file/diff`（#81/#240）、mount-history（#262/#266）或
mount-blame（#283/#285）。

## 显式服务侧构造

```rust
pub fn router_with_workers_and_mount_file_diff(
    old_pool: Arc<SearcherPool>, // 已加载不可变固定 old 快照（持有 reader lease）
    new_pool: Arc<SearcherPool>, // 已加载不可变固定 serving new 快照（持有 reader lease）
    static_dir: Option<PathBuf>,
    workers: usize,
    cors_origins: Vec<String>,
    authorized_mount_roots: Vec<AuthorizedMountRoot>,
) -> Router
```

- 只有显式调用该构造器时才注册路由并 advertise；默认 router、retained
  router、单仓 file-diff、仅有 mount-history/blame opt-in、无 static 配置等
  均不注册。无 `static_dir` 时未注册路径为 404；配置 `static_dir` 时沿用
  SPA static fallback（HTML，不是 mount-diff JSON）。
- 构造时一次性捕获 `old_snapshot_id`/`new_snapshot_id`、两端 pool 与唯一共享
  `AuthorizedMountRoot` 列表；之后运行期移动 CURRENT、live HEAD/工作树和 dirty
  worktree 都不影响固定 pair。A=A 是合法固定 pair（请求必须精确
  old=A&new=A），结果 `same_blob=true`，不创建第二套隐式 loader。
- 两端是否为同一已加载 pool 只按构造时实际 `Arc::ptr_eq` 身份判断（绝不以
  相等显示 pin 字符串猜测）：同一 `Arc<SearcherPool>` 同时作为 old/new 时，
  复用 `run()` 已取得的 serving Searcher 作为双端，不再对同一容量 1 pool 做
  第二次 checkout；不同 capture 即使显示 generation label 相同也保持独立
  reader 获取。
- 每次请求经共享 admission + spawn_blocking：`run()` 先取得 new pooled
  connection；独立 old pool 再取得其 pooled connection（同一 pool A=A 复用）。
  独立 old pool 暂无可 idle reader 时返回 typed 503 `busy`（retryable=true +
  `Retry-After: 1`，不是 500 internal），释放占用后立即恢复 200。成功、失败、
  取消、预检拒绝、503 busy 和 HEAD（不进入 worker）都会释放已取得连接，不泄漏
  reader lease。

## 请求

- 严格 query whitelist：必填 `old_snapshot_id`、`new_snapshot_id`、literal
  workspace `path`；可选的明确 bounded #80 options：
  `max_output_bytes`（1..=1048576，default 262144）、`max_lines`
  （1..=10000，default 2000）、`timeout_ms`（1..=30000，default 5000）；
  `context_lines` 固定 3。未知 key（含 `root`/`mount`/`project`/`commit`/
  `revision`/`HEAD`/`CURRENT`/`context_lines`/`limit`/`cursor` 等）、重复 key、
  畸形 percent/非法 UTF-8、空/符号/小数/溢出/超上限值均 typed 400，不 clamp。
- 只做一次 form/percent decode，不写回、不二次 decode；`+` 按标准 form 解码为
  空格，字面 `+` 用 `%2B`。
- 缺/空/纯空白（Rust `trim().is_empty()`）`old_snapshot_id`/`new_snapshot_id`
  或空 `path` 为 400；非空 raw pin 逐字节比较，不 trim。错/交换（配置 old≠new
  时 old/new 互换）、同端重复导致不匹配、padded/未知 pin 均 409
  `snapshot_mismatch`，在 admission/reader/Git 之前。`path` 必须为 literal
  normalized workspace-relative path（`mount + '/' + repo-relative`），不接受
  请求指定 root/repo/mount/commit/revision/HEAD/CURRENT。
- HEAD 显式 `405 Method Not Allowed` + `Allow: GET` + 空 body，无 admission/
  store/reader/Git 工作；其他非 GET 方法 405。

## 响应（闭集 26 字段）

`docs/api/schemas/mount-file-diff-response.schema.json` 定义成功 200 闭集：

- 固定身份/路径：`old_snapshot_id`、`new_snapshot_id`、`mount`、`project_name`、
  `old_recorded_commit`、`new_recorded_commit`、`workspace_path`、
  `repo_relative_path`、`path`。不含 local root、authorization mapping、
  workspace provenance block、Git stderr 或主机绝对路径；`workspace_path =
  mount + '/' + repo_relative_path`，`path == repo_relative_path`。
- 完整 bounded diff：`old_commit`、`new_commit`、`old_blob`、`new_blob`、
  `same_blob`、`context_lines`、`max_output_bytes`、`max_lines`、`timeout_ms`、
  `hunks`（6 字段 hunk / 4 字段 line）、`output_bytes`、`line_count`、
  `complete`、`truncated`、`shallow`、固定 `diff_note`、
  `incomplete_reasons`（固定顺序/唯一）。
- `old_commit == old_recorded_commit`、`new_commit == new_recorded_commit`、
  `same_blob == (old_blob == new_blob)`、`same_blob=true` 时 `hunks=[]`/
  `line_count=0`/`output_bytes=0`/`truncated=false`（shallow same-blob 仍
  `complete=false, incomplete_reasons=["shallow_repository"]`），预算 partial
  只含完整 hunk 且永不冒充 complete；不返回历史全量/分页/cursor/源码文本/
  commit message/根目录。
- 独立 `check_mount_file_diff_data_semantics`（`tools/test_api_v1_schema.py`）
  校验闭集 26 字段、mount/project/path 身份关系、recorded commit/commit 一致、
  动态 options 边界，并把共享 diff 字段投影到 `check_file_diff_data_semantics`
  使用实际 options 预算校验全部 hunk/line/partial/same_blob/output 不变量。

## 错误映射（全部脱敏，无 root/Git stderr/账号/主机路径）

- 400 `bad_request`：query 白名单/编码/重复/未知、缺失/空/blank pin 或空 path、
  非法 workspace path、非法 options。
- 404 `not_found`：workspace path 不属于任何捕获 mount（`MountNotFound`）；
  404 `mount_file_uncaptured`：有效 mount 路径但任一端未捕获/该侧实际缺失
  （`UncapturedFile`；不猜 deletion/rename/空文件，不提供可补参数重试的暗示）。
- 409：`snapshot_mismatch`（错/交换/padded pin、serving/old/new 身份不符）、
  `snapshot_revision_unavailable`（dirty/unknown/legacy/非 Git/非法 commit）、
  `history_repository_unavailable`（非 Git/worktree root）、
  `history_repository_unsupported`（partial/promisor/不支持的 effective diff
  配置）、`history_object_missing`（缺 commit/tree/blob 对象）、
  `file_diff_repository_identity_mismatch`（跨端 mount/project/root 身份不一致
  或底层 repository identity mismatch）、`file_diff_unsupported_change`
  （add/delete/rename/mode-only/symlink/非普通 blob/binary attribute）、
  `file_diff_non_text_blob`（NUL/非 UTF-8）、`file_diff_input_too_large`
  （单端 blob >4MiB）、`mount_file_provenance_unavailable`（legacy/dirty/
  unknown/invalid/重叠/nested provenance、ambiguous mount、captured blob
  与固定 Git blob 不一致）、`mount_file_authorization_unavailable`（缺失/
  重复/相对/错误/alternate root 授权映射或 mount root mismatch）。
- 500 `history_git_unsupported`（Git <2.45）、sanitized `internal`；503 `busy`
  （admission 队列超时，retryable=true + Retry-After）。所有身份/provenance/
  授权/hash preflight 拒绝均发生在任何 Git 子进程之前（零 Git）。

## CLI `xref serve` 显式配置（#294）

独立本地 loopback-only operator 配置入口（默认 `xref serve` 不启用、不 advertise）：

```text
xref serve -i <index> --bind 127.0.0.1 --snapshot <NEW_GENERATION> \
  --mount-diff-old-snapshot <OLD_GENERATION> \
  --mount-diff-root mount-one=<ABSOLUTE_LOCAL_ROOT> [--mount-diff-root ...]
```

- 必须同时给出显式 `--snapshot <NEW_GENERATION>`（serving 端，拒绝缺失/空/纯空白，
  不允许隐式或保留名 CURRENT）、`--mount-diff-old-snapshot <OLD_GENERATION>`（old 端，
  非空、拒绝保留名 CURRENT 与未知 generation）与至少一个 repeatable
  `--mount-diff-root MOUNT=ABSOLUTE_LOCAL_ROOT`；缺少任一伙伴参数在 index load/
  bind 前 typed 非零退出并指明对应 flag。
- `--mount-diff-root` 使用与 history/blame 相同的结构校验（首 `=` 分割、规范化
  workspace-relative mount key、当前平台绝对 root、拒绝空/重复/相对/畸形 key），
  但诊断只提 `--mount-diff-root`；它是一套**独立**授权列表，不从
  `--mount-history-root`/`--mount-blame-root` 借用（同一 mount 必须显式出现在
  各自列表）。
- 非 loopback `--bind`（含 `0.0.0.0`/`::`/非 loopback IP）在 index load/bind 前
  拒绝。两端 pool 均用 `open_generation_with_required_lease` fail-closed
  （old 端容量 1；new 端 workers 容量）；若 old 与实际加载的 new 是同一 generation
  ID，则复用同一 serving pool Arc（#292 构造器按 `Arc::ptr_eq` 走同 pool A=A 路径，
  不二次 checkout，连续请求可用）。不同 generation 保持独立 pool/capture。
- 复用共享 `router_with_workers_settings_with_mount_history` 装配，因此现有
  `--root`、`--mount-history-root`、`--mount-blame-root`、paged history、
  symbol/tree opt-in、h2c、static/CORS 等旗标语义保持且可与 mount-diff 共存；
  `--file-diff-old-snapshot`（单仓固定 file diff）与本切片 mount-diff 不支持在同一
  `serve` 组合，启动前在 index load/bind/Git 之前非零拒绝并同时指明两个 flag；
  不静默丢弃任何已启用能力。capabilities 只增加
  `features.mount_file_diff=true`、`/api/v1/file/mount-diff` 与闭集
  `mount_file_diff_pair{old_snapshot_id,new_snapshot_id}`，绝不包含 roots、mappings、
  commits 或 host 路径。
- `--mount-diff-*` 只配置/装配进程，不新增 diff evaluator；请求/响应仍直接委托
  #292 route / #290 库 / 26 字段 schema 与 raw Git oracle。

## Capabilities

默认 capabilities 仍为 37 endpoints / 35 features / 76 limits，不宣称本路由；显式注册时增加 endpoint/feature/pair 后为 38/36/76。
仅当显式构造注册时增加：`endpoints` 中 `/api/v1/file/mount-diff`、
`features.mount_file_diff=true`、闭集 `mount_file_diff_pair:
{old_snapshot_id,new_snapshot_id}`（最多两个公开 snapshot ID；A=A 允许；new 必须
等于顶层 `snapshot_id`）；不暴露 roots、mappings、commit 或 host 路径。与
`file_diff`/`file_diff_pair`、`mount_file_history`、`mount_file_blame` 独立
耦合，可并存。

## 测试

- `crates/xref-server/tests/file_mount_diff.rs`：真实临时 Git 两个同名相邻
  mount（`mount-one`/`mount-two`）固定 A/B、Unicode/空格/`+`/`%2B`、CRLF、无
  末尾 LF、unchanged、mode-only、binary/add/delete/rename、C/dirty live；真实
  loopback TCP 与 #290 库、raw `git diff`/blob oracle 对拍 26 字段；覆盖
  options 默认/自定义/partial、不同 pool A=A 与同一容量 1 pool A=A（连续两次
  200、same_blob/空 hunk、reader 恢复可用）、不同 capture 同 label 独立 pool
  的 old reader 暂被占用时 typed 503 busy 与释放后恢复 200、capabilities、
  默认 router 无 route/claim、错/交换/padded/未知 pin、严格 query/path/options、
  404 uncaptured/not_found、provenance/authorization/alternate root、missing
  blob typed `history_object_missing`、`GIT_TRACE` 零 Git 身份拒绝与正例只读
  命令、双端 pool available connections 释放。
- `crates/xref-cli/tests/mount_diff_serve.rs` + `crates/xref-server/tests/mount_diff_serve_config.rs`：
  真实 `xref serve` 子进程/TCP + 两同名相邻 mounts A/B/C、Unicode/CRLF/no-final-LF、
  mode-only/missing-blob/same-blob/partial、A=A 连续请求、错/交换 pin、无旗标默认
  404/不 advertise、缺失伙伴旗标/未知 generation/非 loopback/relative/duplicate/
  malformed mapping 在 index load/bind 前失败、`GIT_TRACE` 授权前置零 Git、
  组合 opt-in 独立授权双向不借用、`--root` 组合共存、`--file-diff-old-snapshot`+
  `--mount-diff-*` 组合在 index load 前拒绝、两端 required reader lease 持有与进程
  退出释放（stale lease 不活跃）、26 字段与 #292 库/raw Git oracle 对拍及
  CURRENT/index/repo 指纹不变。
- `tools/test_api_v1_schema.py`：`MountFileDiffSchemaContractTest` 覆盖
  schema/OpenAPI/语义 checker 正负控与 capabilities 独立耦合；现有
  `check_file_diff_data_semantics` 改为参数化预算并被投影复用，旧 #81/#240/#283
  默认行为/测试保持不变。

## MCP sibling（#298，`openxref_mount_file_diff`）

`xref mcp` 新增第 25 个只读本地工具 `openxref_mount_file_diff`，薄映射本文默认
`GET /api/v1/file/mount-diff`；不改变 HTTP/库/索引/授权、旧 24 工具、context、
CLI/Web/retained router，不做跨 mount/全仓 diff、pair 发现、自动换代/热切、
自动重试/分页或单仓 `file/diff` fallback。严格闭集 schema：required 显式 raw
非空 `old_snapshot_id`/`new_snapshot_id` 与 literal normalized workspace
`path`（`mount/repo-relative`）；缺/空/纯空白/错类型 pin、非法 path（空/
>4096 UTF-8 bytes/控制/NUL/反斜杠/绝对/穿越/`.`/`..`/空段）及未知字段本地 typed
400 零 backend 请求；非空白 padded/wrong/swapped/CR/LF pin 原样一次编码转发，
由后端返回 typed 409 `snapshot_mismatch`；path 字面量不 trim/不大小写/Unicode
归一化/不二次 decode，一次 percent/form 编码；optional strict integer
`max_output_bytes` 1..=1048576 default 262144、`max_lines` 1..=10000 default
2000、`timeout_ms` 1..=30000 default 5000（`context_lines` 固定 3 不可传；省略
不发送沿用 HTTP 默认，绝不 clamp；null/float/string/bool/array/object/越界本地
400 零请求）。`additionalProperties=false`；每次结构合法调用恰一次 GET，无
capability preflight、隐式 pin/自动 pair 发现、自动 re-pin/retry/fallback/分页
或额外读取。200 响应完整闭集 26 字段直接作为 `structuredContent` 与 `response`
（无 wrapper，text JSON 相等），不重造 diff 或猜测缺失历史；Rust validator 校验
双 pin/workspace path 与 `mount + '/' + repo_relative_path` 身份、mount/project/
recorded commit/old+new commit+blob/same_blob/OID/dynamic options/固定 diff_note、
6 字段 hunk + 4 字段 line/header 数值/cursor/no_newline/EOF/顺序/行数/byte 下界、
complete/truncated/shallow/incomplete_reasons 与 output/line/timeout/shallow cap
耦合；`same_blob` 不等于完整，零 hunk partial 绝不报 unchanged/complete；200 错
pair 映射 typed 409 `snapshot_mismatch` + re-pin hint，畸形/局部矛盾返回 typed
internal，后端 typed 400/404/409/500/503 原样透传并带 `_meta.http_status`/
retryability，错误不泄露 roots/mappings/Git stderr/主机路径。Rust validator 与
Python `check_mount_file_diff_data_semantics` 共用
`tools/fixtures/mount-file-diff-validator-parity.json`（8 正控/24 负控）做 parity
断言；真实临时多仓 Git A/B/C、两同名相邻 mounts、#294 显式 operator pair、
`xref serve`→记录 loopback TCP→stdio MCP 与直连 HTTP 完整 JSON 对拍（Unicode/
空格/`+`/`%2B`/CRLF/no-final-LF、same_blob、真实 line_limit partial、mode-only/
missing object/uncaptured/not_found、错/交换/padded pin、A=A 连续调用、旧 pin/
dirty live 隔离、本地 malformed 零请求、每合法恰一 GET）在
`crates/xref-cli/tests/mcp_mount_file_diff_serve.rs`；官方 SDK 1.27.0 独立多仓
mount server fixture 真实调用/直连 HTTP 对拍与本地 400 零请求/错/交换/padded pin
409/uncaptured 404/mode-only 409 校验同步于 `tools/verify_mcp_sdk_interop.py`；
历史 report verifier 保留 24-tool 档位。
