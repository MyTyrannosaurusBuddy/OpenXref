# 只读 Git 文件/目录历史 adapter、分页会话与 HTTP 入口（#45/#70/#83/#84/#92/#93/#95/#96）

本文件覆盖库内只读 Git history adapter（`crates/xref-index/src/history.rs`，
#45）及其固定快照进程内分页会话（#83）、固定快照单目录 first-parent 库查询
（#92）、固定提交单文件历史的只读 HTTP 入口
（`GET /api/v1/file/history`，#70，见 `docs/api-v1.md` 第 4.2 节；HTTP 入口无
分页 cursor，保持 #70 契约）。#84 的 loopback-opt-in 文件分页 HTTP 适配
（`GET /api/v1/file/history/pages`）、#95 的目录库内分页会话和 #96 的目录分页
HTTP 适配（`GET /api/v1/directory/history/pages`）是各自独立的协议层，详见下文
与 `docs/api-v1.md` §4.5/§4.7。固定快照的行范围只读 blame 库接口（#77）与同仓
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

## 固定快照分页会话（#83，库内进程对象）

`crates/xref-index/src/history.rs` 提供 `open_file_history_session` /
`open_file_history_session_for_snapshot` 返回 `FileHistorySession`，以及
`next_page(page_size) -> FileHistoryPage`。它是**进程内对象**，不实现
Serialize、不落盘、不进入 URL/HTTP/CLI/Web/MCP；现有
`recent_file_history*` 与 `GET /api/v1/file/history` 完全不变（HTTP 仍无分页
cursor）。

```rust
use xref_index::history::{
    open_file_history_session_for_snapshot, FileHistorySessionOptions,
};

let mut session = open_file_history_session_for_snapshot(
    repo_root,
    &manifest_json, // 与一次性历史相同的 clean/git/full-commit 校验
    "src/a.c",
    FileHistorySessionOptions::default(),
)?;
loop {
    let page = session.next_page(20)?;
    // page.entries 仅包含本页；commits_scanned/output_bytes 为会话累计值
    // page.has_next 表示还有未检查的固定序列 commit；page.range_exhausted
    // 只表示固定范围检查结束，page.complete 还要求无 partial reasons
    if !page.has_next {
        break;
    }
}
```

- **启动绑定与只读校验**：打开时一次性校验 options、完整 40/64 hex commit、
  规范化 literal path（<=4096 字节，无绝对路径/`..`/`.`/空段/反斜杠/控制
  字符）、Git >=2.45、单一 worktree top-level、非 partial/promisor clone、
  clean 快照 `source_revision`（dirty/unknown/legacy/非 Git 返回 typed
  `SnapshotRevisionUnavailable`）、recorded commit 与路径 blob。**repo_root
  在 open 时即 canonicalize 为已验证的绝对根并保存**，打开及之后所有 Git
  调用都用该绝对根 `git -C <absolute-root>`，不再依赖调用进程 CWD（打开后切
  CWD 不影响分页；相对 repo 路径只在 open 时解析一次）。随后仅用一次
  `rev-list --max-count=max_commits_scanned+1` 捕获有界祖先序列（最多保存
  `max_commits_scanned` 个 commit id，并记录是否仍有更早祖先），不预取任何
  commit metadata 或命中结果。之后不再读 HEAD/CURRENT/工作树/新 generation；
  推进 HEAD、改脏工作树、发布新代均不改变已建立会话的结果（见测试）。
- **会话预算（累计，不是每页重置）**：
  `FileHistorySessionOptions { max_commits_scanned（默认 256，上限 4096）,
  max_output_bytes（默认 256 KiB，上限 1 MiB） }`。`max_commits_scanned` 限制
  整个会话最多用 `diff-tree` 检查多少个未检查 commit（未命中的 commit 也消耗
  预算）；`max_output_bytes` 限制整个会话所有页返回 entries 的序列化 JSON
  字节累计和。小页大小不能绕过任一预算，也不会重置预算。`page_size` 由每次
  `next_page` 传入，严格校验 `1..=MAX_HISTORY_PAGE_SIZE`（上限 100；
  `DEFAULT_HISTORY_PAGE_SIZE=20`），非法值在任何 Git 调用前返回既有 typed
  `HistoryError::InvalidLimit { limit: page_size, max: 100 }`。
- **顺序、命中与不重跑**：每页只对尚未检查的 commit 按固定序列顺序调用
  `diff-tree --no-commit-id --name-only -r -m --root -z -- <path>`（与 #68/#70
  相同：merge 相对任一 parent 改变路径即计入，literal pathspec，不跟随
  rename）；仅命中的 commit 才 `cat-file commit` 读取 metadata。不会再次
  `rev-list`、不会对已检查 commit 重跑 `diff-tree`/`cat-file`；`GIT_TRACE`
  测试逐 commit 计数证明第 2 页及之后没有重复查询。稀疏路径不会提前停下：
  未命中或某页恰好在命中处装满时仍照常返回；若后续只剩未命中 commit，下一页
  可以是空 entries 的正常页（不报错、不重置预算）。
- **页字段**：`recorded_commit`、`path`、`page_size`、
  `max_commits_scanned`、`max_output_bytes`、`entries[]`（与
  `FileHistoryEntry` 相同）、`commits_scanned`（会话累计**已消耗**扫描计数）、
  `output_bytes`（会话累计**已消耗**输出字节）、`has_next`、`range_exhausted`、
  `complete`、`truncated`、`shallow`、`renames_followed=false`、
  `rename_boundary_note`、`incomplete_reasons[]`。成功页上两者等于已交付
  累计值；失败会话不返回页（见下）。
- **两种结束语义分开**：
  - `has_next`：本会话的固定有界序列中仍有未检查 commit，且 output cap 尚未
    触发；调用方可以继续取下一页。下一页可能因稀疏路径而 entries 为空；若
    当前页恰好装满且在最后一个固定 commit 上，`has_next=false`。
  - `range_exhausted`：固定有界序列已全部检查，且不存在被
    `max_commits_scanned` 截掉的更早祖先。它只表示“固定范围检查完了”，
    不保证历史完整：shallow 或 output cap 可令 `range_exhausted=true` 但
    `complete=false`。
  - `complete = range_exhausted && incomplete_reasons.is_empty()`：仅当整个
    固定范围检查完且没有任何 cap/shallow partial 原因时才为 true；中间页
    （`has_next=true`）恒为 false，最后一页若 `shallow` 或有 cap 原因也绝不
    标 complete。
  - `truncated` 只反映 cap 类原因（`commit_scan_limit_reached` /
    `output_byte_limit_reached`），不因分页装满、不因 shallow 而 true。
  - `incomplete_reasons[]` 按 `commit_scan_limit_reached`、
    `output_byte_limit_reached`、`shallow_repository` 顺序给出会话累计 partial
    原因（可并存，例如达到扫描上限且 output cap 同时触发，或 shallow 与
    output cap 并存）；无 `limit_reached`（页大小是分页，不是截断）。
  - **扫描上限**：当 bounded 序列（`max_commits_scanned`）全部检查完且
    `rev-list` 还看到第 `max_commits_scanned+1` 个祖先时，带
    `commit_scan_limit_reached`、`truncated=true`、`range_exhausted=false`、
    `complete=false`；即使该页 entries 为空或恰好装满也不伪装完整。
  - **输出上限**：当某命中 entry 的序列化字节累计将超过
    `max_output_bytes`（或 raw commit 对象超过 1 MiB 读取上限）时，不包含该
    entry，记录已检查该 commit 的扫描计数并永久进入 output-cap 终态：
    `output_byte_limit_reached`、`truncated=true`、`complete=false`、
    `has_next=false`，不再继续扫描后面的 commit；`1` 字节上限返回空 entries
    的 partial 页，绝不是空 complete。
  - **终态幂等**：会话进入终态（完整、scan cap、output cap）后再次调用
    `next_page` 返回空 entries 的终态页，累计计数与 reasons 不变，不再发起
    任何 Git 查询。
- **页中 Git/对象错误 → 永久稳定失败态**：`next_page` 循环中任一
  `diff-tree`/`cat-file` Git 或对象错误会立即把该 typed 错误保存进会话并返回
  本次错误；失败页本地已收集的 entries 不交付，已成功处理迭代推进的
  `next_index`/`commits_scanned`/`output_bytes` 不回滚（这些计数是**已消耗**
  而非已交付；失败 commit 自身与后续 commit 不计入）。之后该会话**任何**
  `next_page`（无论对象是否恢复、无论 page_size 是否合法）都只返回同一个
  存储的 typed 错误，不再 spawn Git，绝不返回成功页或 `complete=true`；调用方
  必须丢弃该会话并重新 open 新会话重试。该契约同时保证已检查记录不会在失败
  后悄悄消失并被后续完整页跳过。
- **同类模式体检（#83 返工记录，不改既有行为）**：`pinned_file_blame*` /
  `pinned_file_diff*` 不持有跨调用的 repo_root 对象，只在单次同步调用内用
  调用方传入的 `repo_root` 调 `git -C`；本票未改其行为。若未来需要防护
  “单次调用期间别处同时改进程 CWD”的边缘场景，可比照本会话在入口统一
  canonicalize，另开票处理。
- **语义对拍**：在一次性 oracle 自身可表示的范围内（entries 不超过
  `limit`、扫描不截断、输出预算足够），任意页大小拼接的 entries 逐字段等于
  固定 commit 的一次性 `recent_file_history` 结果且无重无漏；页大小 1/2/3/6/
  默认/100 覆盖恰好在页末、装满但仍有未检查 commit、空页、merge、rename 边界、
  中文/空格/字面 `%`/`a[1].txt`/`-dash.txt` 等 literal 路径；scan cap 在
  上限前/恰达上限/覆盖全部、output cap 用小页累计验证；shallow 每页都带
  `shallow_repository` 且 `complete=false`。
- **错误**：非法页大小返回既有 typed `HistoryError::InvalidLimit`（`limit`
  为 page_size，`max=100`）；打开时会话 options 复用
  `InvalidCommitScanCap`/`InvalidOutputByteCap`，缺 commit/tree/祖先对象返回
  `CommitUnavailable`/`MissingObject`，打开后分页过程中缺对象在该页返回
  typed `MissingObject` 并将会话置为上述永久失败态（不返回空/不完整成功页，
  后续同会话调用只返回同一错误）；partial/promisor 配置仍按 #68
  规则 `UnsupportedRepository` 拒绝，Git 版本/只读 config 保护完全复用既有
  `run_git` 白名单与环境隔离。

## 固定快照单目录 first-parent 历史（#92，库内单次查询）

`crates/xref-index/src/history.rs` 提供 `directory_first_parent_history` /
`directory_first_parent_history_for_snapshot`、`DirectoryHistoryOptions`、
`DirectoryHistory`、`DirectoryHistoryError`（以及
`DIRECTORY_RENAME_BOUNDARY_NOTE`）。这是**仅库内**的
单次只读查询：不做 HTTP/Web/MCP/分页/跨项目/全祖先图/目录重命名追踪/历史全文
索引，不改 #70/#83 单文件协议，不新增持久化格式或依赖 #67。

- **入口与只读约束**：低层入口显式接收完整 40/64 hex `recorded_commit` 与非根
  规范仓库相对目录路径（`validate_path`：非空、无绝对路径/`.`/`..`/空段/
  反斜杠/控制字符、长度 <=4096；首尾空格、中文、字面 `%`/`_`/`*`/`[1]` 等均
  按原字面）；oracle 入口 `directory_first_parent_history_for_snapshot` 仅从
  clean single-repo manifest 的 `source_revision` 取固定 commit（dirty/
  unknown/legacy/非 Git 返回 typed `SnapshotRevisionUnavailable`，绝不读
  CURRENT/HEAD/脏工作树）。复用 #68/#70 的 Git >=2.45、单一 worktree
  top-level、`GIT_NO_LAZY_FETCH=1`、partial/promisor 拒绝、`GIT_CONFIG`
  移除、可选锁/literal pathspec 关闭与环境隔离，不 checkout、不 fetch、不
  从 CURRENT/脏工作树补历史；错/缺 commit 返回 `InvalidCommitId`/
  `CommitUnavailable`，部分克隆返回 `UnsupportedRepository`。这些共享保护
  错误通过 `DirectoryHistoryError::History(HistoryError)` 透出；锚定 commit
  上的目录必须存在且为 Git **tree**：普通文件（blob/symlink/gitlink）与缺
  目录分别是 typed `DirectoryHistoryError::DirectoryUnavailable`，带明确
  `reason`，绝不当空历史。
- **first-parent 语义与 tree OID 比较**：入口严格校验 shape 后只调用一次
  `git rev-list --first-parent --max-count=max_commits_scanned+1 <full-commit>`
  取得有界 first-parent 序列（白名单只接受该固定形状或既有单文件
  `--max-count` 形状与完整 commit，拒绝任意 flag/顺序/非法上限）。随后对每个
  被检查 commit 以固定 shape `git ls-tree -z <full-commit> -- <literal-path>`
  取得**同一字面目录路径**的 tree OID（不 `-r`、不读 blob、不逐文件 diff；
  `rev-parse`/`ls-tree`/`rev-list`/`cat-file` 参数只放行固定安全形状）；
  沿途直接比较的每个 distinct tree OID（含锚点、父树与 scan lookahead 那一项）
  都用受限 `cat-file -t <full-tree-oid>` 核验本地存在且类型为 tree（不递归子树、
  不读 blob、不 fetch）；缺失返回 typed `MissingObject { object: tree_oid }`，
  绝不伪造空历史或 `complete=true`。缺失路径或 non-tree 条目（例如目录被同
  路径 blob 替换，或 blob 被目录替换）本来就是“无目录树”，正常按 None 比较，
  不误报缺对象。与第一父提交的同路径 tree OID 不同（树新增、递归内容变化、删除，
  含 tree→blob/blob→tree 边界一次）才记录该 commit 一次；真实根 commit 与
  “无目录”比较（根处缺少该目录不记录）；merge 仅在它改变了第一父的同路径树
  时记 merge 自身一次，旁支提交不单列；目录 rename 当同路径删除/新增处理、
  不跟随，也不把 `src/a` 与 `src/ab` 之类前缀当命中。tree OID 查询有缓存：
  锚定树 OID 验证后复用，每个被检查 commit 只读自身/父树所需 OID，
  `ls-tree` 调用数 <= `commits_scanned + 1`（被 `max_commits_scanned` 截断时
  父 lookahead 树 OID 读取计入上界，但不计入 `commits_scanned`）。除末项为
  判定真实根/边界读取该 commit 对象 `parent` header（并复用于命中 entry）外，
  仅命中 commit 才 raw `cat-file commit` 读取并复用 `FileHistoryEntry` 元数据
  （`commit`/`parents`/author/email/times/subject；不附文件 diff）。
- **浅历史与缺对象**：`rev-parse --is-shallow-repository=true` 时始终返回
  `shallow=true`、`incomplete_reasons` 含 `shallow_repository`、
  `complete=false`（即使无 cap，保守 partial 政策保留）。first-parent 序列
  末项按该 commit 对象自身的 `parent` header 分三种情况，不再用仓库全局
  shallow 一刀切：被 scan cap 截断（`has_more_ancestry`）不做根/边界判定；
  序列完整且末项**自身无 parent header**（真实根）即使仓库因旁支 shallow
  而全局 shallow，仍与“无目录”比较并记录根创建；序列完整但末项**有 parent
  而 parent 不可得**（真实 shallow 边界）跳过判断，**绝不与“无目录”比较而
  误报根创建/删除**。边界之前的新提交正常与第一父 tree OID 比较。缺对象
  （缺祖先 commit 的 `rev-list`、缺根/祖先 tree 的 `ls-tree`、直接比较的
  distinct tree OID 缺失的 `cat-file -t`）返回 typed `MissingObject`，不伪造
  空历史或完整结果；历史路径本来没有目录树的正常情形不误报。
- **预算、结束语义与字段**：`DirectoryHistoryOptions { max_commits_scanned
  （默认 256，硬上限 4096）, max_output_bytes（默认 256 KiB，硬上限 1 MiB） }`，
  每次调用独立，无 result limit/无分页；非法值复用 typed
  `InvalidCommitScanCap`/`InvalidOutputByteCap`。每检查一个 commit（命中或未
  命中）`commits_scanned += 1`；`output_bytes` 为返回 entries 的序列化 JSON
  字节累计。命中 commit 的 raw metadata 超过 1 MiB 或该 entry 加入后超过
  `max_output_bytes` 时不包含该 entry，记录已检查该 commit 并停止扫描后续
  commit；`max_output_bytes=1` 可返回空 entries 的 partial，绝不是空 complete。
  `DirectoryHistory` 字段：`recorded_commit`、`path`、`max_commits_scanned`、
  `max_output_bytes`、`entries[]`（`FileHistoryEntry` 复用）、`commits_scanned`、
  `output_bytes`、`has_next`、`range_exhausted`、`complete`、`truncated`、
  `shallow`、`renames_followed=false`、`rename_boundary_note`、
  `incomplete_reasons[]`。结束语义沿用 #83 三分：
  - `has_next`：本次单次查询因 output cap 提前停止时，固定有界窗口（前
    `max_commits_scanned` 个 first-parent commit）仍有未检查 commit 则为 true
    （没有继续分页的 API 调用）；完整结束、scan cap 用完窗口或 output cap
    恰在窗口最后一个 commit 时为 false。
  - `range_exhausted`：固定有界窗口全部检查且不存在被 `max_commits_scanned`
    截掉的更早 first-parent 祖先（`rev-list` max+1 lookahead 判定）；scan cap
    或 output cap 提前终止时为 false，shallow-only 可为 true。
  - `complete = range_exhausted && incomplete_reasons.is_empty()`；
    `truncated` 仅反映 cap 类原因（scan/output），不因 shallow 变 true；
    `incomplete_reasons[]` 固定顺序 `commit_scan_limit_reached`、
    `output_byte_limit_reached`、`shallow_repository`（可并存）；`has_next` 与
    `range_exhausted` 不会同为 true；未查完绝不标完整。
- **HTTP 适配（#93）**：只读 `GET /api/v1/directory/history` 是上述
  `directory_first_parent_history_for_snapshot` 的薄 adapter（不重排/过滤/扫表、
  不改本库语义）；严格 query 白名单/编码、预算不 clamp、错 pin/目录/对象/内层
  错误 typed 分流、HEAD 显式 405 + `Allow: GET` 零副作用、独立 capability 与
  limits 详见 `docs/api-v1.md` §4.6 与 §2.4。Web 非根目录显式只读面板（#94，
  `web/src/main.ts`，独立 `directoryHistoryToken`、普通文本 entries、只读
  partial/错误/竞态与零自动请求约束）亦见 §4.6 Web 段。
- **测试与回归**：`crates/xref-index/tests/git_directory_history.rs` 8 项真实
  临时 Git：独立 oracle（`git rev-list --first-parent` + 每 commit 目标 tree
  OID/`rev-parse`+`cat-file -t`，`git show` metadata 逐字段）对拍递归子目录、
  同名前缀 `..._extra`、删除再创建、真实根、第一父 merge 树变化与不变化、
  rename 不跟随、字面中文/空格/`%_[]` 路径、blob↔tree 类型变化；A/B 固定
  manifest + 后续 C/dirty/untracked 不泄入且 `.git`/worktree 字节不变；shallow
  边界（含 anchor 恰为边界、scan/output 与 shallow 原因并存）不误报根创建且
  永不 complete；**混合浅仓**（旁支 depth-1、主分支首父链完整含真实根）仍
  返回 `[head, second, root]`，把主分支 `second` 标成真实 shallow 边界时仍不
  记 second 为根；只删目标目录直接 tree 对象（保留 commit/root/上级 tree）→
  typed `MissingObject { object: tree_oid }` 不 complete，历史路径本来无目录
  的对照正常 complete；commit scan cap、output cap（两 entry/1 byte/恰在最后
  commit/与 scan cap 并存）、单 root output cap；缺父 commit / 缺 root tree
  对象 typed `MissingObject`；非法 options/commit/路径/文件/缺目录/dirty/
  legacy/错 pin/non-Git/partial marker typed 拒绝。`crates/xref-index/tests/
  git_directory_history_trace.rs` 1 项 `GIT_TRACE` 证明：每次查询仅一次
  `rev-list --first-parent --max-count=...`、`ls-tree` 调用 <=
  `commits_scanned+1`（有界时恰为 `commits_scanned+1`）、仅命中 commit 读
  `cat-file commit`、无 `diff-tree`/`diff`/`blame`/blob read/fetch/checkout/
  status 且 repo/worktree 字节不变。回归 #70/#83：`git_history` 9、
  `git_history_paged` 10、`git_history_paged_trace` 1 及 `history::tests`
  6 项全部保持通过（directory 8 + trace 1 + 单文件/分页 20）。

## 固定快照单目录首父链历史库内分页（#95，进程内会话）

`crates/xref-index/src/history.rs` 在 #92 单次查询之外新增进程内分页会话：
`open_directory_history_session` / `open_directory_history_session_for_snapshot`
返回 `DirectoryHistorySession`，`next_page(page_size) -> Result<DirectoryHistoryPage,
DirectoryHistoryError>`；`DirectoryHistorySessionOptions`（与
`DirectoryHistoryOptions` 同字段/默认/校验：`max_commits_scanned` 默认 256/上限
4096、`max_output_bytes` 默认 256 KiB/上限 1 MiB）为会话累计预算。常量
`DEFAULT_DIRECTORY_HISTORY_PAGE_SIZE=20`、`MAX_DIRECTORY_HISTORY_PAGE_SIZE=100`
（非法 page_size 0/超上限返回包装的 `HistoryError::InvalidLimit`，不进 Git）。
会话是**不 Serialize、不落盘、不进 URL/HTTP/CLI/Web/MCP** 的进程内对象；不改
#92 单次查询与 #70/#83 单文件协议，不新增持久化格式或服务端入口。

- **打开绑定**：复用 #92 的 options/commit/路径/Git>=2.45/单一 top-level/
  partial-promisor 拒绝/Git 版本保护；**repo_root 在 open 时即 canonicalize
  为已验证绝对根并保存**，打开及之后所有 Git 调用都用该绝对根 `git -C`，打开后
  切换调用进程 CWD 不影响分页。打开时校验锚定目录存在且为 tree、tree OID 本地
  存在（固定 shape `cat-file -t`）并一次性执行唯一一次
  `rev-list --first-parent --max-count=max_commits_scanned+1 <commit>` 捕获有界
  序列（最多保存 `max+1` 含 lookahead，供被 scan cap 截断窗口的最后一项做父树
  比较；`range_exhausted` 仍以是否看到超出 scan cap 的祖先判定）。之后不再读
  HEAD/CURRENT/worktree、不再跑 `rev-list`。
- **分页与不重查**：每页 `next_page(page_size)` 只检查尚未检查的 first-parent
  commit；页循环在 `entries.len() == page_size` 时无条件停止（不依赖后续 push
  成功；输出上限失败立即终止），不会为填页额外扫描下一个候选 commit。每项用
  缓存后的同路径 tree OID 比较 commit 与第一父（必要时提前读取并缓存父/lookahead
  tree OID，下一页复用缓存不重复 `ls-tree`）；直接比较的 distinct tree OID 用
  固定 shape `cat-file -t <full-tree-oid>` 只核验本地存在/类型一次（不递归
  子树、不读 blob、不 fetch），缺失为 typed `MissingObject`。每个 commit 的
  `ls-tree` 最多一次；仅命中项读取 raw `cat-file commit` 元数据（末项为判定真实
  根/边界读一次 commit header，若命中复用不重复读取，若未命中不保留进度），
  未命中 commit 不读取提交元数据；条目按 API 顺序（新→旧）返回完整路径与既有
  `FileHistoryEntry` 字段（不含 diff）。`GIT_TRACE` 测试逐 commit 证明后续页不
  重跑 `rev-list`、不重查已检查 commit、不重复读取同一元数据。
- **三分结束语义与累计预算**（沿用 #83）：
  `commits_scanned`/`output_bytes` 为**会话累计消耗**，小页大小不重置预算。
  `has_next` 表示固定有界序列中仍有未检查 commit 且 output cap 未触发（下一页
  可能为空页，例如稀疏路径只剩未命中 commit）；`range_exhausted` 表示有界窗口
  全部检查且无被 `max_commits_scanned` 截掉的更早祖先；`complete =
  range_exhausted && incomplete_reasons.is_empty()`（最后一页不等于完整历史）。
  `truncated` 只反映 scan/output cap，不因页大小或 shallow 单独为 true；
  `incomplete_reasons` 固定顺序 `commit_scan_limit_reached`、
  `output_byte_limit_reached`、`shallow_repository`（可并存，shallow 原因在每页
  都出现）。达到 scan cap 的终页 `has_next=false`、`range_exhausted=false`、
  `complete=false`；output cap 命中即不包含该 entry、计入已检查该 commit 并
  持久进入 output-cap 终态（1 字节 cap 返回空 partial，后续空页幂等）；terminal
  后重复 `next_page` 返回空终页、计数/原因不变、不再调用 Git。
- **浅历史与末项分类**：复用 #92 口径——shallow 仓库每页 `shallow=true`、
  `complete=false`、含 `shallow_repository`；末项按自身 commit `parent` header
  判定，`parents.is_empty()` 的真实根即使仓库全局 shallow（旁支 depth-1）也
  记根创建，真实 shallow 边界（有 parent 但不可得）跳过判断不误记根，scan cap
  截断不做根/边界判定。缺对象（open 时锚定树/祖先缺失、分页中 parent tree/
  元数据对象缺失）均为 typed `MissingObject`，绝不伪造空历史或 `complete=true`。
- **失败态（稳定毒化，二选一明示）**：`next_page` 中任一 Git/对象/类型化错误
  会把该 typed `DirectoryHistoryError` 存入会话并立即返回；本页本地已收集
  entries 不交付，之前迭代已消耗的 `commits_scanned`/`output_bytes` 不回滚（失败
  commit 自身不计）；之后任何 `next_page`（无论对象是否恢复、无论 page_size 是否
  非法）都只返回同一存储错误、不 spawn Git，绝不返回成功页或 `complete=true`；
  调用方需丢弃会话重新 open。完整错误示例：非法 options/commit/路径/
  `DirectoryUnavailable` 在 open 即 typed 拒绝，dirty/legacy/non-Git manifest →
  `History(SnapshotRevisionUnavailable)`，partial marker →
  `History(UnsupportedRepository)`，非法 page_size →
  `History(InvalidLimit)`。
- **页字段**：`recorded_commit`、`path`、`page_size`、`max_commits_scanned`、
  `max_output_bytes`、`entries[]`（仅本页）、`commits_scanned`、`output_bytes`、
  `has_next`、`range_exhausted`、`complete`、`truncated`、`shallow`、
  `renames_followed=false`、`rename_boundary_note`、`incomplete_reasons[]`。
  会话提供只读访问器 `recorded_commit()/path()/max_commits_scanned()/
  max_output_bytes()/commits_scanned()/output_bytes()`。
- **测试与回归**：`crates/xref-index/tests/git_directory_history_paged.rs` 6 项
  真实临时 Git（分页大小 1/2/3/6/20/100 与同 options 的 #92 单次 oracle 逐字段
  对拍、恰好填满末页/稀疏 prelude 空终页；真实首父 merge/删除重建/中文空格字面
  `%_[]`/前缀干扰/rename 不跟随；累计 scan cap 4 与多页不重置、累计 output cap
  两 entry 跨页/1 字节空 partial/终态幂等；shallow 边界每页 partial 且不伪造根、
  混合浅仓旁支 depth-1 仍记录主线真实根；缺失目标 tree open 失败与分页中缺祖先
  tree 的永久毒化/恢复对象仍同错/新会话恢复；open 参数与 manifest 校验、A/B 固定
  manifest 会话在后续 C/dirty/untracked 下不泄入且 repo/worktree 字节不变；子进程
  切 CWD 验证 open 时 canonicalize 根）与 `git_directory_history_paged_trace.rs`
  1 项 `GIT_TRACE`（open 唯一一次 `rev-list --first-parent --max-count=...` +
  锚点 ls-tree；page_size=1 每页仅新增所需父 tree 查找、不重查已检查 commit、
  每 commit ls-tree ≤1、仅 4 个命中读 `cat-file commit`（非命中 c2 零读取）、
  tree `cat-file -t` 有界、无 diff-tree/diff/blame/blob/fetch/checkout/status；
  完整终态重复与非法 page_size、output-cap 终态重复均零 Git 调用；repo/worktree
  字节不变）。回归：新增 6+1 全过；既有 #92 单次目录历史 8+trace1、#70 文件历史
  9、#83 分页 10+trace1、history 模块单测 6 保持通过；#93 HTTP 与 #94 Web 不改。

## HTTP 分页适配（#84）

`GET /api/v1/file/history/pages` 是 #83 `FileHistorySession` 的独立 HTTP
适配层（不改 §4.2 `/api/v1/file/history`），详细契约见 `docs/api-v1.md`
§4.5：默认禁用、CLI 需显式 `--file-history-pages` 且 `--bind` 为 loopback；
首次 query 严格只允许 `snapshot_id`/`path`/`page_size`（1..=100，默认 20），
续页只允许不透明 `page_token`；key/value 严格 percent-decode + UTF-8，
未知/重复/预算/root/commit/revision 参数 400。服务端以进程内随机 session
id + blake3 keyed MAC 绑定 snapshot_id/path/位置序号，页面响应原样透出 #83
字段（`has_next`/`range_exhausted`/`complete`/`truncated`/`shallow`/
`incomplete_reasons` 与 consumed 计数），同位置并发/重复 token 串行后至多
一个成功、其余 409 conflict（终态清理后 410 unavailable）；会话有界容量/
空闲过期/最长存活（续页取会话锁后再判过期，非终页成功用完成时刻刷新 idle；
最长寿命仍按创建计算；与 #96 同步修正），终态/失败/过期/重启清理，失败映射
typed HTTP error 不返回空成功；全部请求仍走现有 `run()` admission +
`spawn_blocking`，Git 工作
不占全局 session map 锁；`HEAD` 在新路由显式 405 + `Allow: GET` 且零副作用
（不打开/推进会话、不预留容量、不消费 token、不跑 Git）。实现/测试细节见
`docs/api-v1.md` §4.5 与
`crates/xref-server/tests/file_history_pages.rs`、
`crates/xref-cli/tests/file_history_pages_serve.rs`；#83 库接口与 one-shot
HTTP 行为保持不变。Web 文件历史面板 #85 仅在该路由能力与当前 pin 同时
满足时通过 `Load more` 显式逐页调用（首屏仅 `snapshot_id`/`path`、续页仅
`page_token`），否则回退 #75 one-shot 面板；同文件同 pin 的 Restart 在面板内
新建会话并仅在成功后原子替换旧列表（加载/失败时旧条目保留），导航变化仍立即
丢弃旧列表；Restart 在途时同文件同 pin 再次点击 File history 命中在途守卫
直接忽略，不重建/不发第二首屏；详见 `docs/api-v1.md` §4.5 与
`web/tests/README.md`。

## HTTP 目录分页适配（#96）

`GET /api/v1/directory/history/pages` 是 #95 `DirectoryHistorySession` 的独立
HTTP/会话适配层；不改 #93 单次 `/api/v1/directory/history`、#84 文件分页
`/api/v1/file/history/pages`（合法 `fhp1:` token 行为不变，只新增对 `dhp1:` 的
跨类型显式拒绝）或 #70/#83 协议；无 Web/MCP/跨项目/客户端选 repo/commit/旧版本
跳转/rename 跟随，无持久化游标，也不暴露 work 计数/内部 file_id。完整契约见
`docs/api-v1.md` §4.7，摘要：

- 默认禁用（`ServerOptions.directory_history_pages=false`）返回
  `409 directory_history_pages_unavailable`，
  `capabilities.features.directory_history_pages=false`；CLI 需显式
  `xref serve --directory-history-pages` 且 `serve()` 在打开 pool/router 之前
  要求 `--bind` 为 loopback；程序化
  `router_with_workers_and_directory_history_pages(..., Some(DirectoryHistoryPagesOptions))`
  或 `router_with_workers_and_paged_histories(...)` 显式 opt-in。目录 store 与
  #84 文件 store 独立（容量/TTL/预算/密钥/token 前缀）。
- 严格 query 白名单与一次 percent-decode + UTF-8 校验：首次仅
  `snapshot_id`/`path`/可选 `page_size`（严格十进制 1..=100，默认 20，不
  clamp）；续页仅 `page_token`；`max_commits_scanned`/`max_output_bytes` 等预算
  参数不接受；未知/重复/畸形/组合请求 400。`HEAD` 显式 405 + `Allow: GET`、
  零会话/容量/Git 副作用。
- 首次请求在 loaded immutable manifest `source_revision` 与规范 literal 目录
  path 上打开 #95 会话，固定服务端预算默认
  `max_commits_scanned=256`/`max_output_bytes=262144`（会话累计、query 不可改；
  程序化构造可更严格并反映在 capabilities）；绑定 canonical 绝对授权 root、
  commit、path，不读 live HEAD/CURRENT/worktree，后续新 generation/HEAD/dirty
  不影响已加载 server 与会话。
- 200 原样透出 #95 页字段 + `snapshot_id` + `next_page_token`（`has_next` 时
  存在、终态 null）；`has_next`/`range_exhausted`/`complete`/`truncated`/
  `shallow`/`incomplete_reasons` 与累计计数语义不压平；稀疏窗口空续页、1 字节
  output cap 空 partial、scan/output/shallow 共存原因、终态清理均保留。
- token = `dhp1:{sid}:{seq}:{mac}`，进程内随机 128-bit sid + 256-bit keyed
  blake3 MAC（域分离并绑定类型+snapshot+path+seq），仅内存保存；文件 token
  用于目录路由 409 `directory_history_page_mismatch`，目录 token 用于文件路由
  409 `file_history_page_mismatch`，且不消费原会话页；非法语法 400
  `invalid_page_token`，绑定/篡改 409 mismatch，未知/过期/终态/失败/重启 410
  `directory_history_page_unavailable`，同位置并发/重复恰至多一个 200、其余
  409 `directory_history_page_conflict`；每会话锁只包该会话 Git 工作，全局 map
  锁仅短临界区，全部通过 `run()` admission + `spawn_blocking`。
- 有界活跃容量默认 32（含 pending 初始预留）→ 确定性 429
  `directory_history_pages_capacity_reached`；idle 默认 300000ms、max lifetime
  默认 1800000ms，惰性 purge；续页在取会话锁后再判过期，非终页成功后用完成时刻
  刷新 idle（Git/处理耗时不算客户端空闲；最长寿命仍按 created 计算；#84 文件分页
  同步修正）；#95 Git/对象失败映射 typed HTTP error 并清理会话（不空成功/不
  complete），恢复对象后重放旧 token 仍 410；重启后旧 token 410。
- 错误按变体分流：首次错 pin 409 `snapshot_mismatch`，路径缺失/非 tree 404
  `not_found`，缺 tree/对象 409 `history_object_missing`，dirty/legacy/非 Git
  409 `snapshot_revision_unavailable`，partial 409
  `history_repository_unsupported`，非 Git root 409
  `history_repository_unavailable`，Git<2.45 500 `history_git_unsupported`，
  内层不变量 500 `internal`。错误 envelope 与
  `docs/api/schemas/error.schema.json` enum 已更新。
- 测试：`crates/xref-server/tests/directory_history_pages.rs` 11 项真实临时 Git
  （#178 新增 raw pin 精确比较/padded wrong pin 零 Git 且不消耗 max_active=1
  容量；默认禁用/opt-in/caps/严格 query 与 token、page_size 1/2/3/20/100 逐字段对拍
  #95 与旧 pin/CURRENT/HEAD/dirty 隔离、累计 scan/output 组合 cap、shallow/
  缺失目标 tree/分页中缺 parent tree 清理、假时钟过期/容量/终态释放、完成时刻
  刷新空闲（处理跨过旧 idle 阈值后立即续页仍成功）、同 token 并发
  1×200+1×409、真实 TCP HEAD 405 零副作用、双向跨类型 token 拒绝、dirty/
  partial/非 Git 错误分流）；`crates/xref-cli/tests/directory_history_pages_serve.rs`
  4 项真实 TCP `xref serve`（loopback/opt-in/caps、HEAD 405+Allow GET 不消费、
  真实 page_size 1/2 #95 对拍 + 保留 B/后续 D+CURRENT+dirty + `GIT_TRACE` 整会话
  仅一次 `rev-list`/no HEAD/参数错零 Git + 重启旧 token 410 新 pin、shallow+
  双向跨类型+分页中缺 tree 409/410/新会话恢复）。回归：既有 #93
  `directory_history`/`directory_history_serve`、#84 `file_history_pages`/
  `file_history_pages_serve`、#95 `git_directory_history_paged*` 全部保持通过。
- 边界：仅 loopback-opt-in 库内分页的 HTTP 适配（#96 原交付不提供 Web UI/MCP；
  Web #101 与只读 MCP #178 `openxref_directory_history_pages` 均为独立薄消费者）；
  不提供持久化 token/自动翻页/AOSP 性能声明。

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
  `GitCommand`、`SnapshotRevisionUnavailable`；目录查询专用
  `DirectoryHistoryError` 包装 `HistoryError` 并新增
  `DirectoryUnavailable { commit, path, reason }`（不改变 #70/#83/HTTP 的
  `HistoryError` 协议）。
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
- 库内文件历史（一次性 + #83 进程内分页会话） + #70 最小只读 HTTP 入口；
  不证明 Git 对象签名/可信历史，不跟随 replace refs
  （`GIT_NO_REPLACE_OBJECTS=1`），本 history 接口不提供 blame/diff 内容、
  跨仓或 UI 入口（固定快照 blame 库见 `docs/git-blame.md`，固定快照单文件
  diff 库见 `docs/git-diff.md`，HTTP blame adapter 见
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

## MCP 只读适配（#167）

`openxref_file_history` 是既有 `GET /api/v1/file/history` 的薄只读 MCP adapter
（库/HTTP 语义保持；服务端仅修复非空 pin 的精确身份边界：仅用
`trim().is_empty()` 判空白必填 400，原始非空 `snapshot_id` 不 trim 地传给
`check_snapshot`，并在 root/Git 访问前完成；前后空格/tab 包裹的 pin 对
A/B、存在或缺失路径均先返回 409 `snapshot_mismatch`）：固定显式 pin、literal normalized
repo-relative path（≤4096 UTF-8 字节；NFC/NFD/空格/`+`/`%`/冒号均为普通字符，
一次 percent/form 编码）、可选严格整数 `limit` 1..=100（默认 20，不 clamp）；
固定沿用 HTTP 默认预算 `max_commits_scanned=256`、`max_output_bytes=262144`，
不暴露 `repo`/`root`/`commit`/`revision`/`cursor`/任意 Git 参数或预算覆盖。
所有结构与边界错误本地 typed 400 零后端请求（含与错 pin 组合），仅结构合法
且在上限内的请求发一次 GET，保留后端 pin-priority 409 `snapshot_mismatch` +
re-pin hint、404/409/500 typed 错误与完整 15 字段响应（`recorded_commit`、
`entries[]` 的 commit/parents/author/time/subject 顺序、`commits_scanned`、
`output_bytes`、`complete/truncated/shallow`、`renames_followed=false`、
`rename_boundary_note`、`incomplete_reasons` 等）；无 capability 预检、隐式
补 pin/自动 repin/retry/分页/隐式读源码/Git fetch/checkout。真实 Git
A/B/M/C（merge 多 parent、rename 不跟随、literal 路径、dirty/未 pin C、
shallow/dirty/legacy/非 Git/partial/missing object/limit/output cap）与明确
标注的受控 mock backend 测试见 `crates/xref-cli/tests/file_history_serve.rs`；
官方 MCP Python SDK 1.27.0 真 stdio/proxy 与直接 HTTP 及独立 raw Git oracle
对拍见 `tools/verify_mcp_sdk_interop.py`。服务端 `GET /api/v1/file/history`
路由/参数/默认值保持不变，MCP 适配器只在本地更严格拒绝未知字段并只发送
`snapshot_id`/`path`/可选 `limit`。

## MCP 只读适配（#174）

`openxref_directory_history` 是既有 `GET /api/v1/directory/history`（#93）的
薄只读 MCP adapter：必填显式原始非空 `snapshot_id` 与 literal normalized 非根
repo-relative 目录 `path`（≤4096 UTF-8 字节；NFC/NFD/中文/空格/`+`/`%`/glob-like
字面段普通处理，一次 percent/form 编码）；固定沿用 HTTP 默认预算
`max_commits_scanned=256`、`max_output_bytes=262144`，不暴露/发送 budget
override、`repo`/`root`/`commit`/`revision`/`limit`/`cursor`/`page_token` 或任意
Git 参数，无 cursor/capability 预检/隐式补 pin/trim/归一化/自动 repin/retry/
分页/fetch/checkout/fallback。结构与边界错误（含错 pin + 非法结构）本地 typed
400 零 backend；合法请求恰一次 GET；非空 padded/wrong pin（含缺失目录）在
root/Git 前返回 typed 409 `snapshot_mismatch` + re-pin hint，不 trim、不 404。
完整 16 字段响应原样透传（`snapshot_id`/`recorded_commit`/`path`/
`max_commits_scanned`/`max_output_bytes`/`entries` 的 `commit`/`parents`/
`author_name`/`author_email`/`author_time`/`committer_time`/`subject`/
`commits_scanned`/`output_bytes`/`has_next`/`range_exhausted`/`complete`/
`truncated`/`shallow`/`renames_followed`/`rename_boundary_note`/
`incomplete_reasons`）；缺目录/非 tree 404，dirty/legacy/缺 root/partial clone/
缺对象等 typed 409 原样，partial/shallow/空 partial 绝不压平成 complete 或 404。
服务端 `GET /api/v1/directory/history` 同步窄修非空 pin 精确逐字节比较（仅空/
纯空白判 400，原始非空 pin 不 trim 送 `check_snapshot`，先于 root/Git），其余
#93 语义/响应/分页/Web 不变。测试：`crates/xref-server/tests/directory_history.rs`
新增 raw pin 字节比较用例；`crates/xref-cli/tests/mcp_directory_history_serve.rs`
5 项真实临时 Git/HTTP/raw MCP 测试（A/B/C + 后续 D/CURRENT/dirty、首父 merge、
目录删重建、中文/空格/`+`/`%`/glob-like/NFC/NFD literal 目录、独立 raw Git
first-parent tree OID 与条目元数据 oracle、256 scan cap 空 partial、262144
output cap、shallow、缺对象、dirty/legacy/非 Git/partial clone/无 root、
4096/4097 ASCII/CJK、本地非法零 GET、单 GET 恢复、padded/wrong pin + 缺目录
`GIT_TRACE` 零增长与正确 pin 缺目录/正控增长）；官方 SDK 1.27.0 真 stdio/proxy
与直接 HTTP/独立 raw Git oracle 对拍在 `tools/verify_mcp_sdk_interop.py`
（当时 15 工具，A/B proxy 精确 104/78 请求）。

## MCP 只读适配（#176）

`openxref_file_history_pages` 是 #84 `GET /api/v1/file/history/pages` 的薄只读
分页 MCP adapter（默认仍禁用，必须显式
`xref serve --file-history-pages --bind loopback`；未启用时透传 typed 409
`file_history_pages_unavailable`，绝不空页/404/空成功）。工具 annotations 为
`readOnlyHint=true`、`destructiveHint=false`、`openWorldHint=false`，本工具与
#178 `openxref_directory_history_pages` 均 `idempotentHint=false`（其余 15 个
只读工具保持 `idempotentHint=true`）：续页
`page_token` 单次消费，丢失 continuation 响应不可盲目重试，重放会得到 typed
409 `file_history_page_conflict`（终态 410 `file_history_page_unavailable`），
必须用显式 pinned `snapshot_id` 重新发起首屏请求。两种严格互斥且
`additionalProperties=false` 的 shape：

- 首次（无 `page_token`）：required 原始非空 `snapshot_id` + literal normalized
  repo-relative `path`（非空、≤4096 UTF-8 字节、无 control/NUL/反斜杠/绝对/
  `.`/`..`/空段；纯空格 path 是合法 literal，仅空 path 非法；NFC/NFD/中文/
  空格/`+`/`%`/colon 按原值一次 percent/form 编码），可选严格整数
  `page_size` 1..=100（默认 20；省略时不发送 query 参数），无 `limit`/
  `cursor`/预算/root/repo/commit/revision 或任意 Git 参数覆盖；
- 续页：仅 required 原始非空 opaque `page_token`，不可附加
  `snapshot_id`/`path`/`page_size`；不 trim/解码/改写/解析 MAC/猜 token；
  空/纯空白/错类型 token 本地 typed 400 `invalid_page_token` 零 GET。

混合/多字段/未知/错误类型/空或纯空白 pin、非法 path（含错 pin + 非法 path）、
`page_size` 0/101/负数/浮点/字符串/null/bool/数组/对象/超 u64 均本地 typed
400 `bad_request` 零 GET；仅结构合法请求恰一次固定 GET，无 capability 预检、
隐式补 pin、trim/normalize、自动分页/重试、re-pin、fetch/checkout 或 fallback。
服务端 `file_history_pages.rs` 同步窄修：仅 `trim().is_empty()` 判断空白必填
400，原始非空 pin 不再 trim 地参与精确比较；padded/wrong pin 在 root/Git/
容量/会话前返回 typed 409 `snapshot_mismatch` + re-pin hint，不打开会话或消耗
容量。429/409/410/400/404/500 等既有 typed 错误原样透传。200 响应完整 18
字段逐字段透出（`snapshot_id`/`recorded_commit`/`path`/`page_size`/
`max_commits_scanned`/`max_output_bytes`/`entries` 原顺序含 merge parents/
`commits_scanned`/`output_bytes`/`has_next`/`range_exhausted`/`complete`/
`truncated`/`shallow`/`renames_followed=false`/`rename_boundary_note`/
`incomplete_reasons`/`next_page_token`）；非终态返回 opaque token、终态
`next_page_token=null` 原样保留；empty/partial/shallow/has_next 与 scan/output
cap 不压平成 complete/404。`structuredContent` 首次为 `{snapshot_id, requested:
{path,page_size}, provenance, response}`（省略 page_size 时 `requested` 为 null，
响应为服务端实际 20）；续页为 `{snapshot_id:<server response snapshot_id>,
requested:{page_token}, provenance, response}`，不解析 token 或接受新 pin。
测试：`crates/xref-server/tests/file_history_pages.rs` 新增 raw pin 精确比较、
root/Git 优先与容量不消耗用例（共 9 项）；
`crates/xref-cli/tests/mcp_file_history_pages_serve.rs` 6 项真实临时 Git A/B/C
+ 后续 D/CURRENT/dirty + merge/literal Unicode/空格/`+`/`%`/NFC/NFD/纯空格
literal path、独立 raw Git entries oracle、page_size 1/2/100/default 20 拼接、
18 字段直连 HTTP 对拍与终态 null、token 单次消费/两独立 MCP session 并发至多
1 成功/重放/终态/重启/实际 dhp1 跨 route/篡改/非空 padding 不误入不消费、
`GIT_TRACE` 错/padded pin 零增长与正确 pin 缺文件正控增长、4096/4097 ASCII/
CJK 与本地非法零 GET、真实 262144 output cap partial/shallow/缺对象、
低容量+注入时钟 TTL+低 scan/output 测试 router 边界（明确生产默认 32 会话/
300000ms/1800000ms/256/262144）以及仅覆盖 500/401/畸形 200 的明确标注受控
mock。官方 SDK 1.27.0 真实 A/B 16 工具、70 checks、proxy 精确 105/107 请求
（A server 未启用验证 409 `file_history_pages_unavailable`，B server 启用
`--file-history-pages` 验证默认 20/page_size 1 五页/100/字面路径/raw Git
oracle/直连 HTTP/73 类 bad_request + 10 类 invalid_page_token 本地零请求/
token 生命周期/2+10 例错与 padded pin/4096/4097/纯空格 path 与恢复），覆盖
`tools/verify_mcp_sdk_interop.py`。

## MCP 只读适配（#178）

`openxref_directory_history_pages` 是 #96 `GET /api/v1/directory/history/pages`
的薄只读分页 MCP adapter（默认仍禁用，必须显式
`xref serve --directory-history-pages --bind loopback`；未启用时透传 typed 409
`directory_history_pages_unavailable`，绝不空页/404/空成功）。工具 annotations
为 `readOnlyHint=true`、`destructiveHint=false`、`openWorldHint=false`、
`idempotentHint=false`（与 #176 文件分页同为单次消费分页工具，其余 15 个只读
工具保持 `idempotentHint=true`）；续页 `page_token` 单次消费，丢失 continuation
响应不可盲目重试，重放得到 typed 409 `directory_history_page_conflict`
（终态 410 `directory_history_page_unavailable`），必须用显式 pinned
`snapshot_id` 重新发起首屏请求。复用 #176 严格 schema/错误/一次性 token 框架，
不改变文件分页/其余 15 个无状态工具/#96 session 状态机。两种严格互斥且
`additionalProperties=false` 的 shape：

- 首次（无 `page_token`）：required 原始非空 `snapshot_id` + literal normalized
  **非根** repo-relative 目录 `path`（非空、≤4096 UTF-8 字节、无 control/NUL/
  反斜杠/绝对/`.`/`..`/空段；纯空白 path 是合法 literal，仅空 path 非法；
  NFC/NFD/中文/空格/`+`/`%`/glob-like/colon 按原值一次 percent/form 编码），
  可选严格整数 `page_size` 1..=100（默认 20；省略时不发送该 query 参数）；
- 续页：仅 required 原始非空/非空白 opaque `page_token`，不可附加
  `snapshot_id`/`path`/`page_size`；不 trim/解码/解析 MAC/猜 token；空/纯空白/
  错类型 token 本地 typed 400 `invalid_page_token` 零 GET。

混合/多字段/未知/错误类型/空或纯空白 pin、空/根/非法/超长 path、`page_size`
0/101/负数/浮点/字符串/null/bool/数组/对象/超 u64、错 pin + 非法结构全部本地
typed 400 `bad_request` 零 GET；仅结构合法请求恰一次固定 GET，无 capability
预检、隐式补 pin、trim/normalize、自动分页/重试、re-pin、budget/repo/root/
commit/revision/limit/cursor 覆盖、fetch/checkout 或 fallback。服务端
`directory_history_pages.rs` 同步窄修：仅 `trim().is_empty()` 判断空白必填 400，
原始非空 pin 不再 trim 地参与精确比较；padded/wrong pin 在授权 root/Git/容量/
会话创建前返回 typed 409 `snapshot_mismatch` + re-pin hint，不打开会话或消耗
容量，#96 session 状态机不变。默认 disabled 409
`directory_history_pages_unavailable`、429 capacity、409 mismatch/conflict、
410 unavailable、400 `invalid_page_token` 及既有 typed 404/409/500 原样透传。
200 响应完整 18 字段逐字段透出（`snapshot_id`/`recorded_commit`/`path`/
`page_size`/`max_commits_scanned`/`max_output_bytes`/`entries` 原 first-parent
顺序含 commit/parents/author_name/author_email/author_time/committer_time/
subject、累计 `commits_scanned`/`output_bytes`、`has_next`/`range_exhausted`/
`complete`/`truncated`/`shallow`/`renames_followed=false`/
`rename_boundary_note`/`incomplete_reasons`/`next_page_token`）；非终态返回 opaque
token、终态 `next_page_token=null` 原样保留，empty/partial/shallow/has_next 与
scan/output cap 不压平成 complete/404，服务端更严格预算配置原样保留。
`structuredContent` 首次为 `{snapshot_id, requested:{path,page_size},
provenance:{endpoint:"/api/v1/directory/history/pages",snapshot_id}, response}`
（省略 page_size 时 `requested.page_size=null`，响应为服务端实际 20）；续页为
`{snapshot_id:<server response snapshot_id>, requested:{page_token}, provenance,
response}`，不解析 token 或接受新 pin。测试：服务端
`crates/xref-server/tests/directory_history_pages.rs` 新增
`directory_history_pages_pin_compare_keeps_raw_pin_byte_literal_and_priority`
（padded/wrong pin 对存在/缺失目录 409、先于 root/Git、容量不消耗）；CLI
`crates/xref-cli/tests/mcp_directory_history_pages_serve.rs` 6 项真实临时 Git
A/B/C+后续 D/CURRENT/dirty、merge first-parent 直接子树变化 + 独立 raw Git
tree OID oracle、不相关子树/兄弟前缀排除、literal 空格/中文/`+`/`%`/glob/
colon 与 NFC/NFD、page_size 1/2/100/default 20、两独立 HTTP/MCP 会话 18 字段
对拍（各自独立 opaque token）、token 单次消费/两独立 MCP session 并发同位置
至多 1 成功/重放/终态/重启/实际 fhp1 跨 route 拒绝且不消耗/篡改不消耗/恢复、
padded/wrong pin `GIT_TRACE` 零增长与正确 pin 缺目录正控增长、4096/4097
ASCII/CJK、纯空格 literal path、真实默认 256 scan cap/262144 output cap/
shallow/缺对象、低容量/短 TTL/低 scan/output 测试 router 边界、明确标注受控
mock（仅 500/401/畸形 200 shape）、token 不落日志/重复请求不开隐式会话。
官方 SDK 1.27.0 真实 A/B 17 工具、当前 proxy 精确 106/140 请求（A server 保持
`--directory-history-pages` 禁用验证 409 `directory_history_pages_unavailable`，
B server 仅启用该 flag 验证目录 pages 默认 20/page_size 1 五页/100/字面路径/
raw Git oracle/直连 HTTP/73 类 bad_request+10 类 invalid_page_token 零请求/
两独立 HTTP/MCP 会话/并发至多 1 成功/token 生命周期/实际 fhp1 跨 route/
padded/wrong pin/4096/4097/纯空格/colon 与恢复）；`fhp1`/`dhp1` raw 与
percent-encoded token 在最终报告输出边界递归脱敏，受控真实 session
continuation failure 负控覆盖 file 与 directory 两种 token，正常 success 输出
零真实 token。

## 测试与复现

```bash
cargo test -p xref-index --test git_history -- --nocapture
cargo test -p xref-index --test git_history_paged -- --nocapture
cargo test -p xref-index --test git_history_paged_trace -- --nocapture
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

#83 新增 `crates/xref-index/tests/git_history_paged.rs` 10 项真实临时 Git
fixture 用例：
- `paged_history_matches_oracle_and_separates_page_end_from_exhaustion`（多页
  大小拼接逐项对拍一次性 oracle，页满不等于范围查完，末页空页/恰在页末；
  终态幂等）；
- `paged_merge_history_matches_oracle_order_and_parents`（merge 顺序/父母/
  命中与 oracle 一致）；
- `scan_cap_is_cumulative_across_pages_and_never_reported_complete`（稀疏命中
  空部分页、上限前/后、小页不绕过累计 scan 预算、head 命中第一页未 partial
  第二页到上限 partial）；
- `output_byte_budget_is_session_cumulative_across_small_pages`（1/2/3 页大小
  累计 output cap、恰好 cap、1 字节空 partial、终态幂等）；
- `shallow_history_is_partial_on_every_page_and_never_complete`（每页
  shallow_repository、complete=false、truncated=false、最后一页也不完整）；
- `established_session_does_not_reanchor_to_advanced_head_dirty_worktree_or_new_snapshot`
  （打开后推进 HEAD/脏工作树/untracked/发布新 CURRENT，已建会话仍只读旧
  commit，git/worktree 逐字节不变）；
- `paged_rename_boundary_and_literal_special_paths_match_one_shot_semantics`
  （rename 不跟随/旧路径 PathUnavailable/`a[1].txt`/`-dash.txt`/中文空格%
  路径与 oracle 一致）；
- `failed_session_is_permanently_poisoned_after_missing_object_mid_page`
  （一页内 D/C/B 成功、A 缺对象失败：失败页不返回，consumed 计数为 D/C/B 的
  扫描/字节且不含 A；恢复 A 后及不同/非法 page_size 重复调用仍返回同一
  `MissingObject`、计数不变、不返回成功页或 complete；重新 open 新会话才
  完整返回 D/C/B/A）；
- `relative_repo_root_is_bound_at_open_across_cwd_changes_in_child_process`
  （独立子进程内用相对路径 `repo` 打开 → 切 CWD 到 canary → 分页结果/计数与
  绝对路径一次性 oracle 逐项一致，不污染父测试 CWD）；
- `session_rejects_invalid_inputs_dirty_legacy_non_git_and_missing_objects`
  （非法 options/页大小/commit/path、PathUnavailable、缺 commit、非 Git、
  dirty/legacy manifest、partial marker、打开时缺祖先和分页中途缺对象的
  typed `MissingObject` 均 fail-closed）。

`crates/xref-index/tests/git_history_paged_trace.rs` 1 项单进程 `GIT_TRACE`
用例 `trace_proves_later_pages_only_query_unseen_commits_without_rev_list_rerun`：
逐页断言 `rev-list` 全程仅 1 次、每个 commit 的 `diff-tree` 全程恰 1 次、只有
命中 commit 的 `cat-file commit` 恰 1 次、未命中不读 metadata、第 2 页起不
重查已检查 commit、终态重复调用零 Git spawn、无 fetch/remote/HEAD/status/
checkout 且 `.git`/worktree 逐字节不变。复现：
`cargo test -p xref-index --test git_history_paged -- --nocapture`；
`cargo test -p xref-index --test git_history_paged_trace -- --nocapture`。
