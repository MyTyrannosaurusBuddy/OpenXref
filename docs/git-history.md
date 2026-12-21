# 只读 Git 文件历史 adapter 与 HTTP 入口（#45/#70）

本文件覆盖库内只读 Git history adapter（`crates/xref-index/src/history.rs`，#45）
与固定提交单文件历史的只读 HTTP 入口（`GET /api/v1/file/history`，#70，见
`docs/api-v1.md` 第 4.2 节）。固定快照的行范围只读 blame 库接口（#77）与同仓
单文件只读文本 diff 库接口（#80）是同一模块内的独立契约，分别见
`docs/git-blame.md`、`docs/git-diff.md`；history 入口本身不返回 diff 内容，
也不提供 UI、rename follow、跨项目历史、CLI/MCP 专用命令、自动 fetch 或
历史索引，也不改核心 workspace/refs/搜索逻辑。

## API

```rust
use xref_index::history::{
    recent_file_history, recent_file_history_for_snapshot, FileHistoryOptions,
};

// 推荐：从已有干净单仓快照的 generation manifest 查询。
// manifest["source_revision"] 必须为 kind=git、status=clean 且带完整 commit；
// dirty/unknown/legacy/非 Git 快照返回 typed HistoryError，绝不当作空历史。
let history = recent_file_history_for_snapshot(
    repo_root,
    &manifest_json,
    "src/a.c",
    FileHistoryOptions::default(),
)?;

// 低层入口：仅当调用方已持有可信的 recorded commit 时直接查询。
let history = recent_file_history(
    repo_root,
    recorded_commit, // 完整 40/64 hex commit id
    "src/a.c",
    FileHistoryOptions::default(),
)?;
```

仓库根目录必须是单个 Git worktree 的 top-level（子目录、普通目录、无 `.git`
或工作树外目录返回 `NotGitRepository`）；路径必须是规范化 repo 相对路径
（非空、`/` 分隔、无绝对路径/`..`/`.`/空段/反斜杠/控制字符，长度 <=4096）。

## 只读与参数安全

adapter 只调用 Git plumbing：`rev-parse --show-toplevel`、
`rev-parse --is-shallow-repository`、`rev-parse --git-path`、`cat-file -t/blob/commit`、
`ls-tree -z`、`rev-list`、`diff-tree`、严格形状的 `var GIT_ATTR_GLOBAL`（仅 diff
路径用于解析全局 attributes 路径）以及严格受限的只读 `config` 查询（仅允许
`--get`/`--get-all` 白名单 key（`extensions.partialClone`、
`core.autocrlf`、`core.eol`、`core.attributesFile`、`core.bigFileThreshold`、
`remote.<name>.promisor`）、
固定 `--get-regexp '^remote\..*\.promisor$'` / `'^blame\.'` / `'^diff\.'`、
`--type=bool --get core.autocrlf`，或
`--type=bool --get-regexp '^remote\..*\.promisor$'`；
`--add`/`--unset`/`--file`/`--global`/赋值等写入或其它形状在 spawn 前拒绝）；
不会调用 `log`/`status`/`fetch`/`checkout`/任何写命令。每条命令都强制：

- `git --no-optional-locks --literal-pathspecs -C <repo> ...`，并设置
  `GIT_OPTIONAL_LOCKS=0`、`GIT_TERMINAL_PROMPT=0`、`GIT_NO_REPLACE_OBJECTS=1`、
  `GIT_LITERAL_PATHSPECS=1`、`GIT_NO_LAZY_FETCH=1`、`GIT_PAGER=cat`、`LC_ALL=C`
  并移除旧式 `GIT_CONFIG`（仅重定向 `git config`，否则会让只读配置检测与
  Git 执行看到不同配置视图）；
- 启动先执行 `git --version`，要求 Git >= **2.45**（上游 v2.45.0 才引入
  `GIT_NO_LAZY_FETCH` 环境变量处理，v2.36/v2.44 均没有；这是对 2.36–2.44 的
  兼容性收窄，需升级 Git 才能使用文件历史）；低于或不识别版本返回 typed
  `UnsupportedGitVersion`（错误文案包含升级到 >=2.45 的可操作提示），不静默
  执行；真实进程边界测试用 fake git 分别报告 2.44.0/2.45.0 验证拒绝与通过路径；
  版本号只是声明，若发行版 backport/裁剪构建在 2.45+ 上仍发生 fetch，请回报
  并附 `git --version` 与 trace，以便评估改能力探测；
- 查询前只读检查 `extensions.partialClone`（非空值即拒绝）与
  `remote.<name>.promisor`（用 `git config --type=bool` 按 Git 布尔语义解析：
  `false`/`no`/`off`/`0`/空串为 false 不拒绝，`true`/`yes`/`on`/`1` 及隐式
  true 才拒绝）；真正 partial/promisor clone 返回 typed
  `UnsupportedRepository`，绝不按需 fetch 后返回 `complete=true`；
- 缺对象导致 `ls-tree`/`rev-list`/`diff-tree`/`cat-file` 失败时映射为 typed
  `MissingObject`（`cat-file -t` 无法读取 recorded commit 仍为 `CommitUnavailable`）；
- 路径参数一律放在 `--` 之后；commit/path 不进入任何选项位或 `-c`/`--upload-pack`；
- 不读取 live worktree 文件作为历史内容；历史始终从 recorded commit 的 Git
  对象库出发，忽略当前 HEAD/脏工作树/未跟踪文件；
- 真实 fixture 测试在查询前后对仓库目录（含 `.git` 与 worktree 文件）逐文件
  哈希对比，断言字节与目录结构不变、无 `index.lock`、不改变 checkout；
  partial clone 测试还用 `GIT_TRACE` 断言无 fetch/remote-helper 行，并断言
  pack 文件与 `.git` 逐字节不变。

## 有界扫描与结果

`FileHistoryOptions`（均严格校验，0 或超上限返回 typed `HistoryError`）：

| 字段 | 默认 | 上限 | 含义 |
|---|---:|---:|---|
| `limit` | 20 | 100 | 返回的最近文件变更条数 |
| `max_commits_scanned` | 256 | 4096 | 从 recorded commit 起最多检查的祖先 commit 数 |
| `max_output_bytes` | 256 KiB | 1 MiB | 返回 entries 的序列化 JSON 字节总和上限 |

扫描方式：`rev-list --max-count=max_commits_scanned+1` 先取得有界祖先提交列表；
按顺序对每个 commit 用 `diff-tree --root -m --name-only -z -- <path>` 判断是否
改变该路径（merge commit 若相对任一 parent 改变该路径则计入；不做默认 history
simplification）；对选中的 commit 用 raw `cat-file commit` 解析 commit metadata
（commit、parents、author、email、author/committer unix 时间、subject），每个
raw 对象还有 1 MiB 硬读取上限。不会把路径 `*`/`?` 当通配符。

`FileHistory` 字段：`recorded_commit`、`path`、`limit`、`max_commits_scanned`、
`max_output_bytes`、`entries[]`、`commits_scanned`、`output_bytes`、`complete`、
`truncated`、`shallow`、`renames_followed=false`、`rename_boundary_note`、
`incomplete_reasons[]`。`HistoryIncompleteReason` 取值：

- `LimitReached`：实际发现超过 `limit` 的变更，只返回 `limit` 条；
- `CommitScanLimitReached`：达到 `max_commits_scanned` 但仍有更早祖先未检查；
- `OutputByteLimitReached`：下一条 metadata 会超过 `max_output_bytes`（或单
  commit 对象超过读取上限）；
- `ShallowRepository`：`git rev-parse --is-shallow-repository` 为 true。

`truncated = 任一 cap 类原因（limit/scan/output）`；`complete = incomplete_reasons
为空`（因此 shallow 即使未截断也是 `complete=false`）。命中任何上限、shallow
或缺对象时不会返回“空且 complete=true”；缺 commit/缺对象/非法路径/非 Git/
dirty 或 unknown 快照均为 typed `HistoryError`（不是空历史）。

## Rename 边界

不跟随 rename（不使用 `--follow`）。结果始终显式带
`renames_followed: false` 与 `rename_boundary_note = "file history is for this
literal repo-relative path only; renames are not followed, so earlier commits
may exist under a different path"`；测试覆盖 `git mv old.txt new.txt` 后查询
新路径只包含 rename 及其后提交、旧路径提交不混入，且旧路径在 recorded commit
已不存在时返回 `PathUnavailable`。

## 错误与限制

- `HistoryError` 变体：`InvalidLimit`、`InvalidCommitScanCap`、
  `InvalidOutputByteCap`、`InvalidCommitId`、`InvalidPath`、`NotGitRepository`、
  `CommitUnavailable`、`PathUnavailable`、`MissingObject`、
  `UnsupportedGitVersion`、`UnsupportedRepository`、`MalformedCommit`、
  `GitCommand`、`SnapshotRevisionUnavailable`。
- 缺对象测试：删除 recorded commit 对象 -> `CommitUnavailable`；删除祖先对象
  -> `MissingObject`；删除普通仓库 tree 对象 -> `MissingObject`（`ls-tree` fail
  closed，不会完整空历史）。真实 `file://` partial clone（`--filter=tree:0`，
  缺 tree）-> `UnsupportedRepository`，无 fetch、pack 和 `.git` 逐字节不变；
  `extensions.partialClone` 标记单独出现也同样拒绝；完整 clone 上
  `remote.origin.promisor` 显式 false（含 no/off/0/空串）不被误拒，true
  （含 yes/on/1/隐式 true）才拒绝。
- shallow 测试：手工 shallow 边界使更早历史隐藏，结果带 `shallow=true`、
  `complete=false`、`ShallowRepository`，不声称完整。
- 默认 scan cap 256：在很长的无关历史中查找一个旧文件变更时可能提前触发
  scan cap，此时显式 `CommitScanLimitReached`/`truncated=true`，调用方可调高
  或缩小查询范围；这是有界性的有意代价。
- 库内文件历史 + #70 最小只读 HTTP 入口；不证明 Git 对象签名/可信历史，
  不跟随 replace refs（`GIT_NO_REPLACE_OBJECTS=1`），本 history 接口不提供
  blame/diff 内容、跨仓或 UI 入口（固定快照 blame 库见 `docs/git-blame.md`，
  固定快照单文件 diff 库见 `docs/git-diff.md`，HTTP blame adapter 见
  `docs/api-v1.md` §4.3）。HTTP 入口（`GET /api/v1/file/history`，必填显式
  `snapshot_id` + `path`，可选 `limit`/`max_commits_scanned`/
  `max_output_bytes`）只读绑定服务端启动时固定的授权本地仓 root（或程序化
  构造未传 root 时回退到 immutable manifest 的 `root`）；请求不能选择仓库
  或 commit。dirty/legacy/非 Git 快照映射 `409 snapshot_revision_unavailable`，
  缺对象映射 `409 history_object_missing`，partial clone 映射 `409
  history_repository_unsupported`，非 Git root 映射 `409
  history_repository_unavailable`；shallow 与 limit/scan/output cap 返回
  `200` + `complete=false`/`incomplete_reasons`；错/旧 pin 为 `409
  snapshot_mismatch`。详见 `docs/api-v1.md` 4.2 节，契约测试在
  `crates/xref-server/tests/file_history.rs`。
- 真实 Git fixture 依赖本机 `git` 命令（与索引 provenance 捕获一致）。

## 测试与复现

```bash
cargo test -p xref-index --test git_history -- --nocapture
cargo test -p xref-index --test git_history_version -- --nocapture
cargo test -p xref-index --lib history
cargo test -p xref-server --test file_history -- --nocapture
```

`crates/xref-index/tests/git_history.rs` 共 9 个真实临时 Git fixture 用例：
clean 快照 metadata/limit；新 HEAD + 脏工作树 + `.git`/worktree 逐字节不变；
limit/scan/output cap 与 shallow；rename 边界 + dirty/legacy 快照拒绝；无 Git/
缺 commit/缺 tree/祖先缺对象、坏参数 typed error；真实 partial/promisor clone
（`--filter=tree:0`）与 `extensions.partialClone` 标记拒绝、`GIT_TRACE` 无 fetch、
pack/`.git` 逐字节不变；完整 clone 上 `remote.origin.promisor` 的
false/no/off/0/空串与 true/yes/on/1/隐式 true 布尔语义；同名文件两仓与
`a[1].txt`/`-dash.txt` literal pathspec；merge fixture parents 与 cap。
`crates/xref-index/tests/git_history_version.rs` 为真实进程边界测试：用 rustc
编译 fake git，分别报告 `git version 2.44.0`（在任何仓库命令前返回 typed
`UnsupportedGitVersion`，日志仅 `--version`）和 `2.45.0`（委托真实 git 完成 history）。
`history.rs` 单测 3 项覆盖 options/path 校验、commit header 解析、只读 config
参数形状（写入型 config 调用在 spawn 前拒绝、测试工作区不存在仍被拒绝）、
`GIT_NO_LAZY_FETCH` env 与 Git 版本解析/2.44 拒绝/2.45 通过。
