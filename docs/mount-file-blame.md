# 固定多仓快照单授权 mount 文件行范围 blame 库接口（#281）

本文件说明 #281 在 `xref-index::history` 增加的**库层**固定多仓快照、单授权
mount 行范围只读 blame 入口。它复用 #261/#262 的固定 mount catalog/clean
commit/捕获文件/授权 root 预检，并直接把已核实的历史仓、记录 clean commit 与
literal repo-relative path 委托给既有 `pinned_file_blame`
（#77/#78/#165/#198）。#283 已在其上增加独立的显式 opt-in HTTP 薄接口
`GET /api/v1/file/mount-blame`（embedding 构造器，或 #285 本地
loopback-only CLI `xref serve --mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT`
repeatable 映射；该 root 列表独立于 `--mount-history-root`，仅显式传入时注册，
非空时要求 loopback bind 并在启动前校验；见 `docs/api-v1.md` §4.9 与
`docs/api/schemas/mount-blame-response.schema.json`）。HTTP 不改变本库语义，
且默认 CLI/retained/Web/MCP、自动授权、跨挂载 diff、索引格式和 #261 既有
`recent_mount_file_history_for_snapshot` 契约保持不变。

## API 与返回

```rust
pub fn pinned_mount_file_blame_for_snapshot(
    snapshot: &Searcher,
    snapshot_id: &str,
    workspace_path: &str,
    start_line: usize,
    end_line: usize,
    authorized_mount_roots: &[AuthorizedMountRoot],
    options: FileBlameOptions,
) -> Result<MountFileBlame, MountFileBlameError>
```

公开类型（`xref_index::history`）：

- `MountFileBlame { snapshot, mount, project_name, recorded_commit,
  workspace_path, repo_relative_path, blame }`；
  - `snapshot: WorkspaceHistorySnapshotIdentity` 为 #261 同一固定快照身份
    （loaded snapshot id、source root、source_revision、workspace_repositories
    原始块）；
  - `mount`/`project_name` 为唯一归属 mount 与捕获 manifest 项目名（绝对路径
    形态项目名拒绝，不泄漏 host 路径）；
  - `recorded_commit` 为该 mount 实际 clean 捕获 commit（不是 declared
    revision、live HEAD、`observed_head`、裸 OID 或 `CURRENT`）；
  - `workspace_path` 为请求的规范化 workspace-relative literal path，
    `repo_relative_path` 为该 mount 内 literal 后缀；
  - `blame: FileBlame` 是未经重写/裁剪的既有 `pinned_file_blame` 结果：
    `recorded_commit`/`path` 为记录的 commit 与 repo-relative path，
    `lines[]` 保留 Git porcelain 实际 `line_number`/`commit`/`source_path`/
    `original_line`；`source_path` 是该 repo 内 porcelain filename（不强制等于
    请求路径、不加上 workspace mount 前缀、不伪造跨挂载 permalink）。
- `MountFileBlameError`：
  - `Blame(BlameError)`（transparent）：复用既有 blame typed errors，包括
    `InvalidMaxLines`/`InvalidOutputByteCap`/`InvalidTimeoutMs`/
    `InvalidLineRange`/`LineRangeTooLarge`/`LineOutOfRange`/
    `UnsupportedConfiguration`/`MalformedOutput` 以及
    `BlameError::History(HistoryError)`（`InvalidCommitId`、`CommitUnavailable`、
    `PathUnavailable`、`MissingObject`、`UnsupportedGitVersion`、
    `UnsupportedRepository`（partial/promisor）、`NotGitRepository`、
    `GitCommand` 等）；
  - `History(HistoryError)`（transparent）：复用 #261 预检的路径规范化错误
    （`InvalidPath`）；
  - `SnapshotMismatch`、`WorkspaceRepositoriesUnavailable`、
    `InvalidWorkspaceRepositories`、`InvalidMountAuthorization`、
    `MountNotFound`、`AmbiguousMount`、`UncapturedFile`、
    `MountProvenanceUnavailable`、`MountNotAuthorized`、`MountRootMismatch`、
    `SnapshotStore`：与 #261 `MountFileHistoryError` 对应变体同名同语义同文案。

## 预检顺序、拒绝与零 Git

顺序固定为：`FileBlameOptions`/行范围校验 → exact snapshot pin → literal
workspace-relative path 规范化 → #261 catalog/selection/provenance 校验 →
唯一 mount 归属 → 绝对路径形态 project 名拒绝 → repo-relative literal path
规范化 → clean captured commit → 快照 store 中捕获文件存在 → 授权映射校验 →
授权 root 与固定快照 `root + mount` canonical 绑定 → 调用
`pinned_file_blame`。最后一步内部仍按其既有顺序执行 options/range/commit/path/
Git version/root/partial-clone/`blame.*` config/shallow/commit/path-at-commit
验证和 bounded blame。

可在 Git 前判定的失败均不产生 Git 子进程（测试用 `GIT_TRACE` 验证拒绝批次 trace
为空）：

- 非法/越界 options 与 range（0 line、start > end、超过 `max_lines`、0 byte
  cap/0 timeout、超硬上限）在预检最前返回 typed `Blame(...)` 错误；
- 错/旧/空/padded/`CURRENT` pin；
- 非规范/绝对/空/控制字符/反斜杠/`..` workspace path、mount 归属缺失/歧义；
- 无可用 catalog、legacy/unknown、畸形/不支持/重叠或嵌套 mount catalog、非法
  或 partial source_revision、dirty/unknown provenance、绝对路径形态 project 名、
  未被索引捕获的文件（含二进制/被跳过文件）或不存在于快照 store 的路径；
- 未提供授权、仅其它 mount 授权、重复/非法 mount key、相对/非法 root；
- 错误 root、同 commit OID 的另一个 checkout、同前缀 sibling 混淆、非顶层目录、
  指向 `.git` 目录或不存在目录的 root（必须 canonicalize 到固定快照
  `source_root + mount`）。

`pinned_file_blame` 阶段才可能启动只读 Git：partial/promisor 仓库、Git 版本不足、
非 Git 仓库、缺失 commit/tree/blob object、有效 `blame.*` 配置、以及真实 blame
调用均保持既有 typed error/incomplete 语义，不会回退到单仓 blame、HEAD/CURRENT、
project 名、裸 OID 或任意 root。完整正例 trace 只含共享只读白名单命令，无
fetch/checkout/status/rev-list/写对象/跨仓命令。

## 行归因与 incomplete 语义

- 直接复用 `pinned_file_blame` 的默认 Git blame 语义：不使用 `-M`/`-C`；保留
  porcelain 实际 source commit/source path/original line/line number。
- `max_lines` 限制请求区间，`max_output_bytes`/`timeout_ms` 限制子进程 stdout
  与墙钟；触发时返回 `Ok(FileBlame)` 但 `complete=false`、`truncated=true` 与
  对应 `BlameIncompleteReason`（`OutputByteLimitReached` 或 `TimeoutReached`），
  绝不当作完整结果。
- 真实 shallow 仓库返回 `shallow=true`、`complete=false` 与
  `ShallowRepository`；partial/promisor 仓库、缺失 object、EOF 越界、非法
  `blame.*` 配置、malformed porcelain 等保持原 typed error 或显式 incomplete，
  不伪装完整。
- 捕获阶段不索引二进制/非 UTF-8/被跳过文件，因此这些路径在本入口先返回
  `UncapturedFile`；未捕获版本、dirty live worktree 版本、跨挂载 moves/copies、
  全仓 blame 缓存和跨仓 Git 命令均不支持。
- 查询严格只读：不写对象/refs/index/worktree、不 checkout、不 fetch/网络、不
  扩大权限；测试对 source workspace、各 mount `.git` 与固定 index 做全树字节
  快照前后对比。

## 测试与本地实跑

`crates/xref-index/tests/git_mount_blame.rs` 使用真实临时公开 Git 仓库：

- 两个同名 `shared/project` mount（`mount-one`/`mount-two`）、同名文件、固定
  A/B commit SHA（含持久化的 `core.autocrlf=false` /
  `core.precomposeunicode=false` / `core.ignorecase=false` /
  `core.quotepath=false` / `commit.gpgsign=false`）、UTF-8/空格/`+`/`%2B`
  路径与 CRLF 内容；直接 `git blame --line-porcelain -L ... <recorded_commit>
  -- <literal path>` + raw 行坐标 oracle 对拍每条 line 的 commit/source_path/
  original_line/line_number。A/B 固定 pin 在 live HEAD 推进到 C、worktree dirty、
  CURRENT 切回/推进后不漂移；同 project/文件/commit OID 的另一 checkout root
  与同 OID 近前缀 sibling (`a`/`a2`) 授权混淆均被拒绝；正常单仓
  `pinned_file_blame` 与 mount history 正例回归。
- `GIT_TRACE` 单进程证明所有预检拒绝（错 pin、非法/未捕获/越界路径、无 catalog/
  legacy/畸形/重叠嵌套、dirty/unknown/directory provenance、绝对 project 名、
  未授权/重复/相对授权、错 root/同 OID alternate/`.git` root、options/range）
  零 Git 子进程；正例 trace 仅含只读 blame/相关查询命令，禁止 fetch/checkout/
  status/rev-list/写命令，且 source workspace/.git/index 字节前后一致。
- 输出 byte cap、shallow、partial/promisor、缺失 tree object 的 typed/incomplete
  语义；真实 `git worktree add` linked worktree mounts（同名 project/文件、不同
  commit、Unicode/空格 mount 名、授权 linked root）对拍 oracle 且只读。既有
  `git_mount_history_split_gitdir.rs` 的 split git-dir 回归保持通过；未下载官方
  Repo，也未重做 Repo split-layout 新 fixture。
- 本地实跑 Windows 原生通过新增测试；WSL/Linux Git 2.43 低于本库既有 Git
  >=2.45 版本门槛，正例预期可能返回 `UnsupportedGitVersion`，由 Linux/macOS
  常规 CI（Git >=2.45）覆盖（详见提交回报）。

#283/#285 HTTP/CLI adapter tests:
`crates/xref-server/tests/file_mount_blame.rs`（真实多仓 Git/TCP/library/raw
Git oracle/query/provenance/authorization/capabilities/read-only 回归）与
`file_mount_blame_trace.rs`（GIT_TRACE 零 Git 拒绝与只读正控）；
`crates/xref-cli/tests/mount_blame_serve.rs` 用真实 `xref serve
--mount-blame-root` 子进程 + loopback TCP 覆盖 default/history-only/
blame-only/both 四模式、独立/同 mount 双显式授权、A/B/rename/CRLF/no-LF/
UTF-8/space/`+`/`%2B`、raw Git oracle、旧 pin/错 root/未捕获/过 EOF、HEAD、
static fallback、已有 opt-in flags 保留、GIT_TRACE 拒绝零 Git 与只读指纹，
`mount_blame_serve_config.rs` 覆盖 programmatic `serve()` 校验/loopback；
`tools/test_api_v1_schema.py` 的 `MountBlameSchemaContractTest` 校验闭集
schema/OpenAPI/语义与 capabilities 独立 feature/endpoint 耦合。普通单仓
blame/http 与 mount-history 既有测试保持通过。

```powershell
cargo test --locked -p xref-index --test git_mount_blame -- --nocapture
cargo test --locked -p xref-index --test git_blame --test git_blame_config_env --test git_blame_config_env_git_config --test git_blame_timeout --test git_mount_history --test git_mount_history_trace --test git_mount_history_split_gitdir --test linked_worktree_capture
cargo test --locked -p xref-server --test file_mount_blame --test file_mount_blame_trace --test mount_blame_serve_config -- --nocapture
cargo test --locked -p xref-cli --test mount_blame_serve -- --nocapture
cargo fmt --all -- --check
cargo clippy --locked -p xref-index -p xref-server -p xref-cli --all-targets -- -D warnings
```

## 限制

- 仅支持已有明确合法 `workspace_repositories` mount catalog、clean Git 捕获与
  捕获文件存在于固定快照 store 的固定快照；嵌套/重叠 mount 拒绝（沿用 #261）。
- 不支持跨挂载 moves/copies、跨仓 committer 归属、未捕获版本、live/dirty 版本、
  全仓 blame 缓存、多仓 blame 分页、默认开启 HTTP/Web UI/MCP 入口或自动授权；
  HTTP 入口仅通过 #283 显式 embedding 构造器或 #285 显式重复本地 loopback-only
  `--mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT` 注册（独立于 history roots）。
- 授权 root 必须 canonicalize 到固定快照记录的 `source_root + mount`；relocated
  clone 或同 commit OID 的 alternate checkout 均 fail-closed。
- 真实执行依赖本机 `git` >=2.45 与既有只读 adapter 保护；不提供隐式 fetch 或
  网络探测/写入。
## MCP sibling（#299，`openxref_mount_file_blame`）

`xref mcp` 新增第 26 个只读本地工具 `openxref_mount_file_blame`，薄映射本文默认
`GET /api/v1/file/mount-blame`；不改变 HTTP/库/索引/授权、旧 25 工具、context、
CLI/Web/retained router，不新增第二套 Git 语义，不做跨 mount/全仓归属、自动
热切/部署或单仓 blame fallback。严格闭集 schema：required 显式 raw 非空
`snapshot_id`、literal normalized workspace `path`（`mount/repo-relative`；非空、
<=4096 UTF-8 bytes、无控制/NUL/反斜杠/绝对/穿越/`.`/`..`/空段）与 strict
positive 1-based closed integer `start_line`/`end_line`（`end_line >= start_line`、
span<=200，绝不 clamp）；fixed budgets max_lines=200/max_output_bytes=262144/
timeout_ms=5000 不可传/覆盖。缺/空/纯空白/错类型 pin、非法 path、null/float/string/
bool/负数/0/超 u64/反向/超 200 行及未知字段（含 root/repo/mount/project/commit/
revision/budget/Git args）本地 typed 400 零 backend；非空白 padded/wrong/CR/LF/
CURRENT pin 原样一次编码转发，由后端返回 typed 409 snapshot_mismatch；path 字面量
不 trim/不大小写/Unicode 归一化/不二次 decode，一次 percent/form 编码，保留
Unicode/空格/`+`/`%`/colon。`additionalProperties=false`；每次结构合法调用恰一次
GET，无 capability preflight、隐式补 pin、自动 re-pin、retry、fallback、分页、
额外请求或 live tree/HEAD/CURRENT/root 读取。

200 响应对拍 #283 闭集 19 字段（snapshot_id/mount/project_name/recorded_commit/
workspace_path/repo_relative_path/start_line/end_line/max_lines/max_output_bytes/
timeout_ms/lines/output_bytes/complete/truncated/shallow/moves_copies_followed/
attribution_note/incomplete_reasons）并直接作为 `structuredContent` 与
`response`（无 wrapper，text JSON 相等）；fail-closed 校验 mount/project/commit/
path/range/固定预算/4 字段 lines 连续覆盖/source_path 原样与 rename 保留/
output_bytes 下界与 cap/complete/truncated/shallow/incomplete_reasons 耦合；
partial/shallow/空 prefix 不压成 complete 空成功，未捕获/缺对象/越 EOF/旧 pin/
未启用不当作成功；200 错 snapshot_id 返回 typed 409 snapshot_mismatch + re-pin
hint，畸形/局部矛盾返回 typed internal，后端 typed 400/404/409/500/503 原样透传并
带 `_meta.http_status`/retryability，不泄露 roots/授权映射/Git stderr/主机路径。

测试：`crates/xref-cli/tests/mcp_mount_file_blame_serve.rs` 覆盖受控 mock 本地
范围/路径/pin/未知字段/畸形响应与真实多仓 fixture（两同名相邻 mount、shallow/
missing mounts、A/B+C/dirty、`--mount-blame-root` 独立授权不借用、Unicode/空格/
`+`/`%2B`、CRLF/no-final-LF、rename、range/EOF/span=200、固定 output cap partial、
错/旧/padded pin、未捕获/not_found/缺对象/provenance/授权/未启用、本地 malformed
零 GET、恰一 GET、只读指纹、raw git blame porcelain/raw blob oracle 与直连 HTTP
19 字段对拍）；Rust validator 与 Python `check_mount_blame_data_semantics` 共用
`tools/fixtures/mount-file-blame-validator-parity.json`（8 正控/32 负控）做 parity
断言；官方 SDK 1.27.0 独立多仓 mount-blame server 真实调用/直连 HTTP/raw oracle
对拍与本地 400 零请求/错/padded/旧 pin 409/past-EOF 400/uncaptured/not_found/
missing object/root-not-borrowed/disabled typed error 校验同步于
`tools/verify_mcp_sdk_interop.py`；历史 report verifier 保留 #297/#298 的 25-tool
与 #299/#300 的 26-tool 历史档位并只对当前 27-tool clean binary 接受新工具集合。真实 Git 测试与
受控 mock 明确分开：真实 fixture 覆盖上述 Git/HTTP/TCP/stdio 行为，mock 仅覆盖
真实路由难以稳定触发的畸形 200 shape/本地 400/typed 500/503 等。
